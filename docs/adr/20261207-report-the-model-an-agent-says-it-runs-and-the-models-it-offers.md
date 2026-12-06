# Report the model an agent says it runs and the models it offers

Status: Accepted

## Context

A client shows a session's model from its config options. An agent that
does not speak ACP leaves the model to its own configuration — the user's
settings, an alias such as `default`, the account's plan — so the adapter
cannot tell from its own arguments which model runs, nor which models the
user may switch to. Claude Code and Codex both say it themselves: Claude
Code answers its SDK control requests with the models it offers and the
model it resolved, and names the model and permission mode at the start of
each turn; Codex's app server names the thread's model and reasoning effort
when the thread opens, and lists its models. Claude Code says nothing until
it runs, and acp-adapter started it only for a session's first prompt.

## Decision

A session's model, and the choices offered for it, are what the agent says,
and a change is made through the agent's own means. To be able to say them
as the session opens, Claude Code is started when its session opens rather
than at the first prompt. A list is written into the adapter only for what
the agent never lists, such as Claude Code's permission modes, and the
agent refuses a value it does not take.

## Alternatives considered

- Keep a list of models in the adapter. It goes stale with each release,
  cannot know what an account or a provider allows, and still could not say
  which model an alias resolves to.
- Start Claude Code at the first prompt as before, and report the model
  once it ran. The client would show no model, or a guess, until the first
  turn, which is when the user most wants to choose it.

## Consequences

- Each open Claude Code session runs a Claude Code process, as each Codex
  session runs an app server.
- What a client is offered follows the user's agent, its version and
  account, without a change to the adapter.
- Until the agent has answered, the session offers what the adapter was
  started with, and updates the options when the agent's answer comes.
