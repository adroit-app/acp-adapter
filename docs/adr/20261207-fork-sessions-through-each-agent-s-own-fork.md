# Fork sessions through each agent's own fork

Status: Accepted

## Context

A client may want to continue a conversation that is still running
somewhere else, such as `claude` open in a terminal. Loading it would run a
second process on the same conversation, and the two would write the same
transcript. ACP's `session/fork` opens a new session with a copy of an
existing session's history instead, leaving the original as it is. How a
conversation is stored, and what a copy of it has to carry, is each agent's
own: Claude Code's transcripts, Codex's threads and Pi's session files
differ, and none of them is a format acp-adapter defines.

## Decision

acp-adapter forks a session by asking the agent to fork it, with the agent's
own means, and advertises `session/fork` only for an agent that has such a
means. It never copies an agent's records itself.

## Alternatives considered

- Copy the agent's records into a new session in the adapter. The adapter
  would have to write formats it does not own and keep up with their
  changes, and it could not do so for an agent whose records it cannot
  reach.
- Fork every agent by starting a new session and giving it the old one's
  history as a prompt. The copy would be a different conversation, without
  the agent's own context, tools and state.

## Consequences

- Whether a session can be forked depends on the agent, and a client learns
  it from the capability.
- A fork is what the agent makes of it: it holds what the agent had
  recorded when it was asked.
- The copy is a session of its own under a new id, which the agent's own
  tools find as they find any of its sessions.
