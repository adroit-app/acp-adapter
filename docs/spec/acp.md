# Agents that speak ACP

What an ACP client gets from an agent that speaks ACP itself — Gemini CLI,
OpenCode, Goose, Qwen Code and the like — run behind acp-adapter with
`acp-adapter acp -- <command> <args>…` or `acp_adapter::wrap::adapter`.

acp-adapter is the agent's ACP client and serves the agent to its own client
as it serves Claude Code and Codex: the same queue, permission
handling and titles, on ACP v2 and v1. What the agent does well passes
through as it says it; acp-adapter fills in only what the shared session
needs and the agent's messages lack.

## Running

The agent is started once when acp-adapter starts, to read what it
advertises in `initialize`, and then once for each session, from the moment
the session opens until it ends, in the session's working directory. An
agent that cannot start, or that answers `initialize` with another ACP
version than v1, stops acp-adapter before it serves anything, with a message
saying why. Every start of the agent, its terminal sign-ins included, runs
with the environment its configuration sets ([environment.md](environment.md)).

acp-adapter speaks ACP v1 to the agent and tells it the client's name as
`acp-adapter`.

A session's id is the id the agent gives it, so the agent's own tools find
the same conversation.

When a session ends, an agent that closes sessions is asked to close it
(`session/close`) and given a few seconds to answer before its process ends.

When the agent's process ends while its session is open, the turn in flight
fails. Every prompt held behind it or sent afterwards fails too, with the
error "the agent has ended". A config change the agent had not answered yet
is refused with the same error.

## What the agent advertises

The client is told what the agent advertised, and nothing it did not:

- `session/load`, when the agent loads sessions: the agent replays the
  session's history, which reaches the client as the history of any agent.
- When the agent resumes sessions, a session a v2 client resumes without
  asking for its history is resumed on the agent, which replays nothing;
  so is any session continued on an agent that resumes sessions but does
  not load them.
- `session/fork`, when the agent forks sessions: the agent forks the
  session, and the new session is the agent's copy, under the id the agent
  gives it. An agent that also loads sessions is asked to load the copy,
  and its history reaches the client as a fork's history; otherwise the
  copy opens without one.
- Images and embedded context in prompts.
- `session/list`, when the agent lists sessions: its sessions, as it lists
  them.
- `logout`, when the agent signs out.
- The sign-in methods the agent runs itself, as it describes them.

The agent is named by its own title or name, followed by `(acp-adapter)`.
What is read from `initialize` decides; the agent's name never does.

## Prompts

A prompt reaches the agent as the client sent it, but for links to image
files. When the agent advertises images, a link with a PNG, JPEG, GIF or
WebP mime type to a file on this machine (a `file:` URI with no host or
`localhost`; on Windows, a path on a drive) reaches it as an image: the
file's data, read when the prompt is sent, with the link's URI. A network
or device path — a Windows share, `\\?\` or `\\.\`, a Unix path starting
`//` — is never read, nor is a path whose escapes hide a separator. A
file's bytes are sent only when they are an image of one of those types,
whatever the link claims, and the image carries the type its bytes show.
Only a regular file is read. An image is given up to 5 MB of base64, the
most the Anthropic API takes, as the model behind the agent may be one of
Anthropic's; it is never resized or re-encoded. A link to a file that
cannot be read within a few seconds, that is not an image of those types or
that is larger than that reaches the agent as the link the client sent, and
so does every link to an agent that does not advertise images. A prompt
whose session closes while its files are read is dropped, with whatever
was sent after it.

A read that stalls, as on a hung network mount, leaves a thread behind
until it returns. Only a few reads run at once across the adapter: while
they are all taken, a prompt's links reach the agent unread.

## What the client sees

- The agent's updates as it sends them: its text and thoughts, tool calls
  with their kinds and titles, plans, available commands, usage. What the
  agent says while a new session opens is told once the session is open.
  Its compactions reach a v1 client only when it advertises
  `session.compaction`, and every v2 client.
- Every message chunk under a message id: the agent's own, or, where it
  gives none, one acp-adapter assigns, shared by the chunks of one message.
- The prompt as acp-adapter tells it, not as the agent repeats it during the
  turn; a loaded session's history keeps the user's messages as the agent
  replays them.
- The title the agent gives the session, which replaces the title taken from
  the first prompt.
- A turn ending as the agent's `session/prompt` answer says.
- The prompt the agent predicts the user sends next, for an agent that
  suggests one, as `prompt_suggestions_update`, only to a client that
  advertises `session.promptSuggestions`. It is offered only while no turn
  runs and no prompt waits; one that comes later is dropped. The next
  prompt, held or queued ones too, a cancel, and the start of a turn
  withdraw it with an empty list; after a cancel, none is offered until
  the next turn begins. A load, a resume or a replay never tells
  one. The library serves it behind the `prompt-suggestions` feature.

## Configuration

A session's config options, such as its model and mode, are the agent's:
the client is given them as the agent opened the session with them,
`session/set_config_option` sets one on the agent and is answered with every
option as the agent then has them, and the agent's updates about them reach
the client.

## Asking the user

Each permission the agent asks for reaches the client as
`session/request_permission` with the agent's own options, and the client's
answer reaches the agent. "Always allow" is the agent's own. A cancelled
turn answers every request still open as cancelled, so the agent never
waits on one.

A request to the client that nothing waits on any more is withdrawn with
`$/cancel_request`: one the agent cancels with its own `$/cancel_request`,
which answers the agent's request as cancelled, and one still open when its
turn is cancelled or ends, when the session closes or when the agent exits.
An answer the client gives after that is dropped.

Form elicitations the agent asks reach clients that support forms with the
agent's schema intact. The answer reaches the agent as given; clients that
do not support forms cancel them. URL elicitations are not advertised.

The agent's requests to read and write the client's files and to run its
terminals reach a v1 client that advertised them, and their answers reach
the agent; the agent is told the client offers exactly those. A v2 client
offers neither, and the agent is told so. A request the client did not offer
is refused as not found.

## Signing in

- An agent that refuses to open a session, or to run a turn, because it is
  not signed in is answered with its own error: `auth_required` (`-32000`)
  for an agent that says so.
- The sign-in methods the agent runs itself are offered to every client.
  `authenticate` (`auth/login` on v2) with one of them runs it on the agent,
  with the `_meta` the client sent, and is answered as the agent answered.
- A session opened after a sign-in uses it as the agent kept it. When the
  agent still refuses to open the session as not signed in, the client's
  last sign-in is run again for that session once, so what the client sent
  with it, such as an API key, reaches it. Signing out forgets the sign-in.
- The terminal sign-in methods the agent advertises — in ACP's shape, or
  with their type and arguments under `_meta` — are never run with
  `authenticate`. `acp-adapter acp` and the programs built on it offer them,
  to a client that advertises `clientCapabilities.auth.terminal`, as the
  adapter's own, with the agent's id, name and description. The client
  reruns the adapter's program with the method's arguments in a terminal,
  which runs the agent's program with the arguments and environment the
  agent gave for the method, without the arguments that make it speak ACP.
  A program embedding the adapter offers them only when it can run them,
  and may offer terminal login methods of its own.
- The `auth_required` error the agent answers with reaches the client as
  the agent gave it, sign-in methods it lists included: those are the
  agent's, not the ones acp-adapter offers.

## Not supported

- Session modes and models apart from config options, including updates
  the agent sends about them, which pass through untouched.
- `session/set_title`; the agent's title still reaches the client.
- Audio in prompts, and MCP servers over HTTP or SSE.
- An agent that speaks only ACP v2.
- A prompt's [context](acp-extensions.md#context-with-a-prompt): ACP has
  no place for text the agent would not replay as the user's message.
- A session's [standing instructions](acp-extensions.md#standing-instructions):
  ACP has no place for them, so they are refused.
- Requests the agent makes of the client other than permissions, form
  elicitations, files and terminals.
