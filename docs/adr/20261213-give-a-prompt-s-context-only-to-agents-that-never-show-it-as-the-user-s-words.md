# Give a prompt's context only to agents that never show it as the user's words

Status: Accepted

## Context

A host has things to tell the agent with each prompt that the user did not
write: a reminder to record its plan, the session's current name, what
changed since the last turn. Put into the prompt, such text becomes the
user's message, shown back to the user live and replayed as theirs on every
load. Agents differ in whether they have a channel for text that is not the
user's: Claude Code reads reminders in a user turn and keeps them out of
the user's messages in its transcript replay; Codex takes context from its
client and gives it to the model as a developer message, apart from the
user's input; Pi and the ACP protocol take a prompt only as the user's
message, which they replay as such.

## Decision

A prompt carries its context apart from its content, and the adapter gives
it to an agent only through that agent's own channel for text that is not
the user's. An agent without such a channel is given the prompt without its
context, and `initialize` says whether the agent is given context, so a
client knows whether it reaches the agent.

## Alternatives considered

- Add the context to the prompt for every agent, marked, and leave the
  marked text out when the adapter replays a session. The agent's own
  interface and history would still show it as the user's words, and a
  user's own text that happened to carry the mark would disappear.
- Leave context to the client, as part of the prompt. Every host would
  show the user words they never wrote.

## Consequences

- A context is never told or replayed as the user's message.
- A client cannot rely on the context reaching every agent; it reads
  `initialize` to know. Pi and agents that speak ACP are not given it.
