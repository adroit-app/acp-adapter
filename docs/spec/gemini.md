# Gemini CLI

What an ACP client gets from Gemini CLI behind acp-adapter, run with
`acp-adapter gemini` or `acp_adapter::gemini::adapter`.

Gemini CLI speaks ACP itself, so it runs as every agent that speaks ACP
does ([acp.md](acp.md)); this page pins what Gemini CLI 0.47 advertises and
what that comes to.

## Running

acp-adapter runs the user's own `gemini` with `--acp`, followed by the
arguments given after `--`, with the user's Gemini CLI settings. It is
started once when acp-adapter starts, to read what it advertises, and then
once for each session, each time with the environment its configuration
sets ([environment.md](environment.md)). A session's id is Gemini CLI's own.

## What Gemini CLI advertises

- `session/load`: Gemini CLI replays a session's history, which reaches the
  client as its history.
- Images and embedded context in prompts, so a prompt's link to an image
  file reaches Gemini CLI as the image ([acp.md](acp.md)). Gemini CLI also
  advertises audio, and MCP servers over HTTP and SSE, which acp-adapter
  does not pass on.
- Its sign-in methods: Google login, a Gemini API key, Vertex AI and an API
  gateway, with the `_meta` Gemini CLI describes them with.

It does not advertise `session/list` or `logout`, and acp-adapter offers
neither for it.

## What the client sees

- Gemini CLI's text and thoughts, its tool calls with their kinds and
  titles, their diffs and locations, and its available commands, as it
  sends them, every message chunk under a message id acp-adapter assigns.
- A title taken from the first prompt; Gemini CLI does not title sessions.
- No usage: Gemini CLI tells token counts only under a `_meta` key of its
  `session/prompt` answer, which acp-adapter does not read.
- Gemini CLI's session modes and models, which it gives when a session
  opens, do not reach the client.

## Asking the user

Each tool call Gemini CLI asks about reaches the client as
`session/request_permission` with Gemini CLI's options: allow once, allow
for the session, and reject. Gemini CLI reads and writes files through a
client that offers to.

## Signing in

- A session does not open while Gemini CLI is not signed in: `session/new`
  and `session/load` fail with Gemini CLI's own `auth_required` (`-32000`).
- `authenticate` (`auth/login` on v2) with one of Gemini CLI's methods signs
  it in. Gemini CLI keeps the method and a Google login for the sessions
  after it; an API key given in `_meta` under `api-key` it keeps only for
  the process it was given to, so acp-adapter gives it again to a session
  Gemini CLI refuses for the lack of it.
