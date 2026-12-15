# Pi

What an ACP client gets from a Pi session behind acp-adapter.

## Running

acp-adapter runs the user's own `pi` in its RPC mode, with the user's Pi
settings, extensions, skills and providers. Each session runs its own Pi
from the moment it opens until it ends.

A session's id is its Pi session's id, so `pi --session <id>` opens the same
conversation, and `session/load` or `session/resume` with the id of a
session Pi has — started by acp-adapter or not — replays it and continues
it. A session that Pi has not recorded cannot be loaded. `session/fork` of
such a session, even one open in another Pi, replays it under a new id and
continues a copy that Pi makes of it, under that id; the session forked is
never written to. `session/list`
lists Pi's sessions in which the user said something, most recently written
first, titled by the name the user gave them or their first message.

Every `pi` acp-adapter starts runs with the environment its configuration
sets ([environment.md](environment.md)). Pi's sessions are found where that
environment says Pi keeps them, or in the directory given with
`--session-dir` (`PiConfig::session_dir`), which acp-adapter passes on to Pi.

A session's [standing instructions](acp-extensions.md#standing-instructions)
are appended to Pi's system prompt, as given, whether the session is new,
loaded or forked.

## Prompts

A prompt may carry text, images, links to files and embedded files; the
adapter advertises images and embedded context. A link to a file reaches Pi
as its path in the text, which Pi reads itself; an embedded file reaches it
as its text under its path; an image as an image. A link that is not a file
reaches it as a link.

A link with a PNG, JPEG, GIF or WebP mime type to a regular file whose bytes
are an image of one of those types reaches Pi as an image of the prompt, of
the type its bytes show, read when the prompt is sent, up to 5 MB of
base64, the most the Anthropic API takes, as Pi's model may be one of
Anthropic's; it is never resized or re-encoded. A linked file that is not
such an image, cannot be read within a few seconds or is larger reaches Pi
as its path, as any linked file does.

## What the client sees

- The agent's text and its thinking, as they stream; the tokens a turn spent
  reasoning show as a count on its usage.
- Each tool call with an ACP kind and a title. Pi's built-in tools are told
  from what Pi documents of them and their arguments: a command by itself, a
  file read, edited or written by its path, a search by what it looks for; an
  edit or a write as diffs, a command's output as a fenced code block, as it
  runs. A tool Pi does not document, such as one an extension adds, is told
  by its name, of kind `other`.
- The context used, the window's size and the session's cost after each
  turn.
- The name the user gave the session as its title, when it opens and
  whenever it changes.
- The model and the thinking level as the session's config options, which
  the client may change. A model that does not think offers no thinking
  level.
- As the session's available commands: `compact`, which compacts the
  conversation, with what the summary should keep as its input; and Pi's own
  commands — its extensions' commands, prompt templates and skills — which
  run as prompts.

## Asking the user

Pi asks no permissions of its own. acp-adapter loads an extension into each
Pi it runs that asks before every `bash`, `powershell`, `write` and `edit` call; the
question reaches the client as `session/request_permission` with the options
allow, always allow and reject. "Always allow" allows the same command, or
the same file tool, for the rest of the session. A rejected or withdrawn
call does not run, and Pi is told the user rejected it.

The extension is loaded from a directory made for that Pi, which only the
user running acp-adapter can enter and which is removed once the Pi ends; no
other user can change what Pi loads.

A confirmation an extension asks reaches the client the same way with the
options yes and no, and a choice among options as a question with one
answer. Text and editor dialogs reach clients that support forms as free
text fields; other clients may dismiss them.

## Not supported

Pi does not give:

- a plan or subagents;
- a way to sign in through ACP: Pi is signed in to its providers as the user
  set it up, there are no login methods, and `logout` is not advertised;
- a way to take the client's MCP servers.

acp-adapter does not serve:

- session titles a client sets;
- session modes;
- a prompt's [context](acp-extensions.md#context-with-a-prompt): Pi takes
  a prompt as one message, which its sessions replay as the user's;
- a sessions directory set only in Pi's settings: pass it with
  `--session-dir`.
