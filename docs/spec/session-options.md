# Options before session setup

ACP v2 clients can read the options a conversation would start with before
creating or resuming it. A query runs no turn, connects to no MCP server and
creates or changes no conversation or history. The choices and current values
come from the agent and its configuration for that workspace and account.

When the adapter offers this capability, a client can provide initial option
values at setup. They are applied in order through the agent before setup is
answered. The setup response reports the resulting choices and values. A
stale or refused value is ignored, and the response reports the value kept.
Malformed entries, unsupported value types and repeated setting IDs refuse the
whole request before it changes a session.

The `session-options` crate feature enables this capability on ACP v2 where
the backend can resolve the choices. It also enables the SDK's corresponding
unstable API. The program enables the feature by default.
