# Read account usage limits only through the agents themselves

Status: Accepted

## Context

Programs embedding acp-adapter want to show, for each agent account, how
much of the plan's usage limit is used and when it resets, whether or not a
session runs. The limits belong to the account and live with each agent's
service.

Claude Code and Codex tell them through what acp-adapter already drives:
Claude Code answers a control request and reports changes during a turn;
Codex's app server answers a request and notifies changes. The other agents
acp-adapter drives tell none through their ACP or RPC. Their limits, where
they exist, are reachable only by calling the provider's service directly
with the credentials the agent stores, as Gemini CLI does internally for its
quota.

## Decision

acp-adapter reads an account's usage limits only through the agent itself:
a request or notification the agent serves, made with the agent's own
program and login. It never reads an agent's stored credentials or calls a
provider's service on its own. Every agent's limits are given in one shape
acp-adapter defines, and an agent that tells none is reported as unsupported
rather than as having no limits.

## Alternatives considered

- Call each provider's usage service with the credentials the agent stores.
  It would cover more agents, but acp-adapter would handle secrets it does
  not own, depend on undocumented services that change without notice, and
  have to keep up with each provider's sign-in refresh.
- Give each agent's limits in the agent's own shape. The program showing
  them would have to know every agent.

## Consequences

- Only agents that tell their limits themselves are supported; an agent
  gains support when it starts telling them.
- acp-adapter stays free of the agents' credentials.
- The shape is acp-adapter's to keep stable across agents.
