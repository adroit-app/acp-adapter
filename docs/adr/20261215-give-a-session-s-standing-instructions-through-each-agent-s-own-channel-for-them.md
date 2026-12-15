# Give a session's standing instructions through each agent's own channel for them

Status: Accepted

## Context

A host has instructions for the agent that hold for a whole session, not
one turn: how to work inside the host and which of its tools to use for
what. Agents read such text with more weight from their system prompt than
from a user message or an MCP server's description, and each offers its
own way to add to it: Claude Code and Pi append to their system prompt from
the command line, and Codex's app server takes developer instructions for a
thread. ACP has no place for it. A prompt's context, which the adapter
already carries, reaches the agent beside one prompt, and only for agents
that keep it out of the user's messages.

## Decision

A client gives a session its standing instructions on setup, and the
adapter hands them to the agent only through that agent's own channel for
instructions that are not the user's. `initialize` says whether an agent
takes them and where they go — appended to its system prompt, or given as a
developer message — and an agent that has no such channel refuses them
rather than dropping them.

## Alternatives considered

- Send the instructions as the session's first user message. The agent
  weighs them as one request among others, its history shows them as the
  user's words, and they are replayed as such on every load.
- Repeat them as each prompt's context. They would cost tokens every turn,
  reach the agent as a reminder rather than as standing instructions, and
  miss the agents that take no context but can append to their system
  prompt.
- Write them into an instructions file in the session's working directory,
  such as `AGENTS.md`. That changes the user's files and reaches every
  other session working there.

## Consequences

- A client that relies on its instructions reaching the agent reads
  `initialize` first; one sending them to an agent that takes none gets an
  error, not a session without them.
- Agents that keep no instructions with their conversation are given them
  again each time a session is set up, so a client sends them on every
  load or resume.
- Each agent supported needs a mapping of its own; agents without a
  channel for instructions are not served.
