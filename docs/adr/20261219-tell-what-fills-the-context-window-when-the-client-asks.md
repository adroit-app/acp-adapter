# Tell what fills the context window when the client asks

Status: Accepted

## Context

ACP tells how much of the context window is used, as two numbers with every
`usage_update`. It does not tell what uses it, so a user whose window fills
up cannot see whether the conversation, the tools or the memory files are to
blame. Claude Code can say, but only when asked, and it counts each time.

## Decision

What fills the context window is the answer to a request of acp-adapter's
own, which the client sends when it wants to show it. An agent that can
answer says so in `initialize`. The parts and their token counts are the
agent's own; the adapter estimates none, and an agent that tells no parts
answers that it has no such method.

## Alternatives considered

- Send the breakdown with every `usage_update`. Claude Code would count
  after every step for clients that show it seldom or never.
- Pass the agent's own `/context` command on and let the client read the
  reply. The reply is text for a person, it enters the conversation, and it
  waits for the turn in progress.
- Estimate the parts from the messages the adapter saw. The system prompt
  and the tools' definitions, often the largest parts, never pass through it.

## Consequences

- A breakdown is as old as the request that read it; a client that wants a
  newer one asks again.
- Clients have to know one more extension, and hide it for agents that do
  not answer it.
