//! Claude Code's MCP servers.
//!
//! Pure: Claude Code is asked with the control requests behind its `/mcp`,
//! which itself works only in a terminal.

use serde_json::{Value, json};

use super::permission;
use crate::mcp::{McpAction, McpAnswer, McpAsk, McpChange, McpServerState, McpStatus};

/// The request for what the client asks, or why it is not made.
pub fn request(ask: &McpAsk) -> Result<Value, String> {
    let McpAsk::Change { server, change } = ask else {
        return Ok(json!({ "subtype": "mcp_status" }));
    };
    // Without it Claude Code could ask the user for no permission.
    if server == permission::SERVER {
        return Err(format!("Server not found: {server}"));
    }
    Ok(match change {
        McpChange::Enable => {
            json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": true })
        }
        McpChange::Disable => {
            json!({ "subtype": "mcp_toggle", "serverName": server, "enabled": false })
        }
        McpChange::Reconnect => json!({ "subtype": "mcp_reconnect", "serverName": server }),
        McpChange::SignIn => json!({ "subtype": "mcp_authenticate", "serverName": server }),
        McpChange::FinishSignIn { callback_url } => json!({
            "subtype": "mcp_oauth_callback_url", "serverName": server, "callbackUrl": callback_url,
        }),
        McpChange::SignOut => json!({ "subtype": "mcp_clear_auth", "serverName": server }),
    })
}

/// What an answer to `ask` says; none when it is not one.
pub fn answer(ask: &McpAsk, answer: &Value) -> Option<McpAnswer> {
    match ask {
        McpAsk::List => Some(McpAnswer::Servers(
            answer["mcpServers"]
                .as_array()?
                .iter()
                .filter_map(server)
                .filter(|server| server.name != permission::SERVER)
                .collect(),
        )),
        McpAsk::Change { .. } => Some(McpAnswer::Changed {
            sign_in_url: text(&answer["authUrl"]),
        }),
    }
}

fn server(told: &Value) -> Option<McpServerState> {
    let status = match told["status"].as_str() {
        Some("connected") => McpStatus::Connected,
        Some("pending") => McpStatus::Connecting,
        Some("needs-auth") => McpStatus::NeedsSignIn,
        Some("failed") => McpStatus::Failed,
        Some("disabled") => McpStatus::Disabled,
        _ => McpStatus::Unknown,
    };
    let transport = text(&told["transport"]).or_else(|| text(&told["config"]["type"]));
    Some(McpServerState {
        name: text(&told["name"])?,
        status,
        error: text(&told["error"]),
        scope: text(&told["scope"]),
        actions: actions(status, transport.as_deref()),
        transport,
        tools: told["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| text(&tool["name"]))
            .collect(),
    })
}

/// Claude Code does not say what it would do, nor whether a connected server
/// was signed in to; signing out of one that was not changes nothing.
fn actions(status: McpStatus, transport: Option<&str>) -> Vec<McpAction> {
    let remote = matches!(transport, Some("http" | "sse"));
    match status {
        McpStatus::Disabled => vec![McpAction::Enable],
        McpStatus::Connecting => vec![McpAction::Disable],
        McpStatus::NeedsSignIn => vec![McpAction::SignIn, McpAction::Reconnect, McpAction::Disable],
        McpStatus::Connected if remote => {
            vec![McpAction::Reconnect, McpAction::SignOut, McpAction::Disable]
        }
        McpStatus::Failed if remote => {
            vec![McpAction::Reconnect, McpAction::SignIn, McpAction::Disable]
        }
        McpStatus::Connected | McpStatus::Failed | McpStatus::Unknown => {
            vec![McpAction::Reconnect, McpAction::Disable]
        }
    }
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn servers(told: Value) -> Vec<McpServerState> {
        match answer(&McpAsk::List, &json!({ "mcpServers": told })) {
            Some(McpAnswer::Servers(servers)) => servers,
            other => panic!("servers: {other:?}"),
        }
    }

    #[test]
    fn a_server_is_told_without_its_configuration() {
        let told = servers(json!([{
            "name": "docs", "status": "failed", "error": "ECONNREFUSED", "transport": "http",
            "scope": "user", "config": {
                "type": "http", "url": "https://example.com/mcp?key=hush",
                "headers": { "Authorization": "Bearer hush" },
            },
        }]));
        assert_eq!(
            serde_json::to_value(&told).unwrap(),
            json!([{
                "name": "docs", "status": "failed", "error": "ECONNREFUSED",
                "scope": "user", "transport": "http",
                "actions": ["reconnect", "sign_in", "disable"],
            }])
        );
    }

    #[test]
    fn what_can_be_done_follows_how_a_server_stands_and_is_reached() {
        use McpAction::*;
        for (status, transport, expected, actions) in [
            ("disabled", "stdio", McpStatus::Disabled, vec![Enable]),
            ("pending", "http", McpStatus::Connecting, vec![Disable]),
            (
                "needs-auth",
                "claudeai-proxy",
                McpStatus::NeedsSignIn,
                vec![SignIn, Reconnect, Disable],
            ),
            (
                "connected",
                "stdio",
                McpStatus::Connected,
                vec![Reconnect, Disable],
            ),
            (
                "connected",
                "sse",
                McpStatus::Connected,
                vec![Reconnect, SignOut, Disable],
            ),
            (
                "failed",
                "stdio",
                McpStatus::Failed,
                vec![Reconnect, Disable],
            ),
            (
                "dozing",
                "http",
                McpStatus::Unknown,
                vec![Reconnect, Disable],
            ),
        ] {
            let told = servers(json!([{ "name": "a", "status": status, "transport": transport }]))
                .remove(0);
            assert_eq!((told.status, told.actions), (expected, actions), "{status}");
        }
    }

    #[test]
    fn the_tools_a_server_gives_are_told_by_name() {
        let told = servers(
            json!([{ "name": "a", "status": "connected", "transport": "stdio",
            "tools": [{ "name": "read", "annotations": { "readOnly": true } }, { "name": "write" }] }]),
        );
        assert_eq!(told[0].tools, ["read", "write"]);
    }

    #[test]
    fn the_adapter_s_own_permission_server_is_neither_told_nor_changed() {
        assert_eq!(
            servers(json!([{ "name": permission::SERVER, "status": "connected" }])),
            []
        );
        assert!(
            request(&McpAsk::Change {
                server: permission::SERVER.into(),
                change: McpChange::Disable,
            })
            .is_err()
        );
    }

    #[test]
    fn each_change_is_the_request_claude_code_takes_for_it() {
        let asked = |change| {
            request(&McpAsk::Change {
                server: "docs".into(),
                change,
            })
            .unwrap()
        };
        let toggle =
            |enabled| json!({ "subtype": "mcp_toggle", "serverName": "docs", "enabled": enabled });
        let named = |subtype| json!({ "subtype": subtype, "serverName": "docs" });
        assert_eq!(asked(McpChange::Enable), toggle(true));
        assert_eq!(asked(McpChange::Disable), toggle(false));
        assert_eq!(asked(McpChange::Reconnect), named("mcp_reconnect"));
        assert_eq!(asked(McpChange::SignIn), named("mcp_authenticate"));
        assert_eq!(asked(McpChange::SignOut), named("mcp_clear_auth"));
        assert_eq!(
            asked(McpChange::FinishSignIn {
                callback_url: "http://localhost:1/callback?code=c".into()
            }),
            json!({
                "subtype": "mcp_oauth_callback_url", "serverName": "docs",
                "callbackUrl": "http://localhost:1/callback?code=c",
            })
        );
    }

    #[test]
    fn a_started_sign_in_tells_the_address_to_open_if_there_is_one() {
        let ask = McpAsk::Change {
            server: "docs".into(),
            change: McpChange::SignIn,
        };
        let url = |told: Value| match answer(&ask, &told) {
            Some(McpAnswer::Changed { sign_in_url }) => sign_in_url,
            other => panic!("a change: {other:?}"),
        };
        assert_eq!(
            url(json!({ "authUrl": "https://example.com/authorize", "requiresUserAction": true })),
            Some("https://example.com/authorize".into())
        );
        assert_eq!(url(json!({ "requiresUserAction": false })), None);
        // Claude Code answers most changes with no response at all.
        assert_eq!(url(Value::Null), None);
    }

    #[test]
    fn an_answer_without_servers_is_no_list() {
        assert_eq!(answer(&McpAsk::List, &json!({})), None);
    }
}
