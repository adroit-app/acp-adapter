# Claude Code

What an ACP client gets from a Claude Code session behind acp-adapter.

## Running

acp-adapter starts the user's own `claude` when a session's first prompt
comes, signed in as the user signed it in, and keeps it for the session. A
Claude Code that ended, as after a cancel, is resumed for the next prompt;
the conversation continues.

A new session's id is Claude Code's session id, so `claude --resume <id>`
opens the same conversation, and `session/load` with an id of a
conversation Claude Code has — started by acp-adapter or not — replays it
and continues it.

## What the client sees

- The agent's text and thinking, as it streams.
- Each tool call with an ACP kind, a title, the files it touches and, for
  edits, the change as a diff; then its result.
- Claude Code's to-do list as the session's plan.
- A subagent's work in a child session of its own, for a client that
  advertises `subagents`; otherwise its tool calls show on the session.
- Context usage and cost after each turn.
- Claude Code's slash commands as the session's available commands.

## Asking the user

Each permission Claude Code asks for reaches the client as
`session/request_permission` with the options allow, always allow and
reject. "Always allow" allows the same command, or for other tools the same
tool, for the rest of the session without asking again.

A question Claude Code asks with options reaches a client that advertises
form elicitation as an `elicitation/create` form, one field per question.
Other clients get its first question as a permission request with one
option per answer.

A cancelled turn answers every question still open, so Claude Code never
waits on one.

## Not supported

- `session/list`, `session/resume`, `session/close` and session modes.
- ACP v2.
