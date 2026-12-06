# Offer the terminal sign-ins an agent that speaks ACP advertises as the adapter's own

Status: Accepted. Supersedes, with
20261206-sign-agents-that-speak-acp-in-with-their-own-methods-on-a-connection-of-their-own.md,
the consequence of
20261206-be-the-acp-client-of-agents-that-speak-acp-and-fill-in-only-what-they-advertise-they-lack.md
that the agent's own sign-in is not offered to clients.

## Context

An agent that speaks ACP may advertise terminal sign-in methods: commands
the client runs in a terminal, rather than `authenticate` on the agent's
ACP connection. Behind acp-adapter, the client starts the adapter's program,
not the agent's, so the agent's methods as it gives them run the wrong
program. The methods an agent runs itself are offered through
`authenticate`
(20261206-sign-agents-that-speak-acp-in-with-their-own-methods-on-a-connection-of-their-own.md);
an agent that signs in only in a terminal, such as Qwen Code, was left with
no way for the client to sign it in.

## Decision

Each terminal sign-in the agent advertises is offered to the client as a
login method of the adapter's program, which, run with it, runs the
agent's program with the method's arguments and environment, without the
arguments that make the agent speak ACP. A program embedding the adapter
offers them only when its own command can take that login; otherwise they
are left out.

## Alternatives considered

- Offer the agent's methods unchanged. The client appends their arguments
  to the adapter's command, which does not know them.
- Run the agent's program with its ACP arguments and the method's, as ACP
  describes for a client of the agent itself. The agent then serves ACP on
  the terminal instead of signing in.
- Run them with `authenticate`, as the methods the agent runs itself. The
  agent says they are for a terminal, and may sign nothing in that way.

## Consequences

- A client signs in an agent behind the adapter the way it signs in
  Claude Code and Codex, whichever kind of method the agent advertises.
- The adapter starts the agent once more, to read its methods, when a
  client runs one.
- A program embedding the adapter decides whether it carries them.
