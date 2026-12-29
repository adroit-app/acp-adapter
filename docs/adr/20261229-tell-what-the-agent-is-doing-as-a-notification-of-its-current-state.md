# Tell what the agent is doing as a notification of its current state

Status: Accepted

## Context

An agent can think for a minute without writing out a word, or write a long
file as the input of a tool call that is told only once it is whole. ACP
tells neither, so the client cannot tell an agent at work from one that
hangs. Claude Code does say both as they stream, as token estimates and as
fragments of the input's JSON; Codex says when it reasons.

## Decision

What the session's own agent is doing, while nothing of it is told yet, is a
notification of acp-adapter's own that carries the whole current value and
replaces the one before; its end is told too. It is a state, not part of the
conversation: it is never recorded or replayed. Only what the agent itself
says goes into it; for an agent that says nothing, nothing is told.

## Alternatives considered

- Tell the tool call as it begins, and update it as its input grows. The
  call would enter the conversation and its history before the agent made
  it, and one cut off would have to be taken back.
- Tell a thought without text. A thought carries what the agent wrote, and
  the history would keep empty ones.
- Pass the agent's own stream on. Every client would have to know every
  agent's format and read JSON that is not finished.

## Consequences

- A client can show it anew at any time from the latest notification alone.
- A client that connects or replays a conversation is not told what came
  before.
- Clients have to know one more extension; those that do not lose nothing.
