# Let clients manage the agent's MCP servers through requests

Status: Accepted

## Context

A session's agent has MCP servers of the user's beside the client's. One that
fails or waits for a sign-in leaves the agent without its tools, and ACP has
no way to see that or to act on it. Claude Code's `/mcp` does both, but only
in a terminal; driven by a program, it tells the user to open one.

## Decision

The MCP servers the agent has, and the changes to them it can make while it
runs, are requests of acp-adapter's own. The agent that runs the session
makes each change itself, and one that can says so in `initialize`.

## Alternatives considered

- Edit the agent's configuration files. A running session would not follow,
  and each agent's format would become acp-adapter's to keep up with.
- Run the agent's command line, as `claude mcp`. It is another process: it
  reaches none of the running session's connections.
- Leave it to the agent's terminal. The user of a client on another device
  may have none.

## Consequences

- What a client can change is what the running agent offers: adding and
  removing servers stays with the agent's own command line.
- Clients have to know one more extension, and hide it for agents that do
  not answer it.
