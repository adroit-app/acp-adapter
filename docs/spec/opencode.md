# OpenCode

What an ACP client gets from OpenCode behind acp-adapter, run with
`acp-adapter opencode` or `acp_adapter::opencode::adapter`.

OpenCode speaks ACP itself (`opencode acp`), so it runs through the backend
for agents that speak ACP, as [acp.md](acp.md) describes: what follows is
what that backend makes of what OpenCode advertises, not a description of
OpenCode kept by name.

## Running

acp-adapter runs the user's own `opencode acp`, with the user's OpenCode
configuration and sign-in. Each session runs its own `opencode acp` from the
moment it opens until it ends, and is closed on OpenCode when it ends.
Every `opencode` acp-adapter starts runs with the environment its
configuration sets ([environment.md](environment.md)).

A session's id is OpenCode's own (`ses_…`), so OpenCode's own tools find the
same conversation.

## What the client is offered

From what OpenCode advertises:

- Images and embedded context in prompts, so a prompt's link to an image
  file reaches OpenCode as the image ([acp.md](acp.md)).
- `session/load`, which replays the session's history with OpenCode's own
  message ids.
- `session/resume` without a replay, for a v2 client that does not ask for
  the history.
- `session/list`, OpenCode's sessions as it lists them.
- `session/fork`, OpenCode's copy of the session, whose history it replays
  as it loads the copy.
- The session's model and mode as config options, and
  `session/set_config_option` to change them on OpenCode.

## What acp-adapter fills in

- Prompts sent while a turn runs are held and run after it, and steering
  stops the turn and runs the steering prompt next, as for every agent.
  OpenCode itself refuses a second prompt while a turn runs, and its own
  steering is not used.
- The session is titled from its first prompt; OpenCode gives the
  conversation no title over ACP.
- Every permission OpenCode asks for closes, answered as cancelled when the
  turn is cancelled.

## Passed through as OpenCode says it

Its text and thoughts under its own message ids, tool calls, plans, its
commands, and usage with cost.

## Not supported

- OpenCode's own sign-in, which runs in its ACP connection.
- `session/delete` and additional directories, which OpenCode advertises.
- The thought tokens OpenCode reports in a turn's answer.
