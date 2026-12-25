# Codex

What an ACP client gets from a Codex session behind acp-adapter.

## Running

acp-adapter runs the user's own `codex` through its app server, signed in
as the user signed it in, with the user's Codex configuration. Each session
runs its own app server from the moment it opens until it ends. Every
`codex` acp-adapter starts — for a session, listing threads, setting a
title, the version check, signing in and out, and the usage read — runs with
the environment its configuration sets ([environment.md](environment.md)),
in the home given (`CodexConfig::home`, as `CODEX_HOME`, over the one that
environment names). Threads are listed, forked and continued in that home,
and its login is the account a session's and the usage read's limits are
of.

It needs Codex 0.163.0 or newer; an older Codex is refused when a session
opens, with a message saying which release is needed.

A session's id is its Codex thread's id, so `codex resume <id>` opens the
same conversation, and `session/load` or `session/resume` with the id of a
thread Codex has — started by acp-adapter or not — replays it with the
times Codex recorded and continues it. `session/fork` of such a thread,
even one still open elsewhere, has Codex copy it into a new thread, whose
id is the new session's, then replays the copy and continues it; the thread
forked is left as it is. `session/list` lists Codex's
threads, most recently updated first, titled by their name or their first
message.

On v2, a replay tells each of the thread's
[turns](acp-extensions.md#turns-on-replay-v2) where it began and ended. A
turn ends with how it ended when this Codex records it; otherwise, when
its last item ended, without a stop reason. A turn Codex records as still
running is left running.

The client's MCP servers reach Codex beside its own, those over stdio or
HTTP.

## Prompts

A prompt may carry text, images, links to files and embedded files; the
adapter advertises images and embedded context. A link to a file reaches
Codex as an `@path` mention in the text, which it reads itself; an embedded
file reaches it as its text under its path; an image as an image, a local
one by its path. A link that is not a file reaches it as a link.

A link with a PNG, JPEG, GIF or WebP mime type to a regular file whose bytes
begin as an image of one of those types reaches Codex as a local image by
its path, of the type its bytes show, which Codex reads itself; the adapter
reads only the bytes that show the type and does not bound the image. A
linked file that is not there, is not such an image or cannot be read
within a few seconds reaches Codex as an `@path` mention, as any linked
file does.

Codex takes `next` prompts into a turn, and takes `now` prompts as `next`
ones: it cannot end a turn at its next step
([delivery](acp-extensions.md#prompts-during-a-turn)). Once Codex has taken
a turn's own prompt, such a prompt is sent to it with `turn/steer`, under
its prompt id, and Codex reads it at its next step. A turn that runs a
built-in operation, such as compacting or a review, takes none in, and
neither does a turn once Codex refused to be steered: those prompts, and a
prompt that names a built-in operation, run as the next turns, in the order
they came. Codex gives back no prompt it was sent.

A prompt's [context](acp-extensions.md#context-with-a-prompt) reaches Codex
with the prompt, as context of the client's own, which Codex gives the
model as a developer message rather than the user's; a loaded or forked
thread does not show it. Each prompt's context is given anew, even when it
repeats, and a prompt without context withdraws what the one before gave,
though the model has already read it. A prompt that names a built-in
operation is given none.

A session's [standing instructions](acp-extensions.md#standing-instructions)
are the thread's developer instructions, which Codex gives the model as a
developer message. A thread loaded or forked with instructions is told them
with its next prompt, as replacing any given before, and not again while they
stay the same; of very long ones, Codex then leaves out the middle. A thread
loaded or forked without any still has those it was given before in its
history.

## What the client sees

- The agent's text and the reasoning summaries Codex writes, as they
  stream; the tokens a turn spent reasoning show as a count on its usage.
- That Codex is reasoning, from when it says it started until it says it
  ended, as the session's
  [activity](acp-extensions.md#_acp-adaptersessionactivity).
- Each command, file change, MCP or tool call, web search and image view as
  a tool call with an ACP kind and a title; a file change as diffs; a
  command's output as a fenced code block (a file Codex reads, in its
  language); when each started and ended, from Codex's own times.
- Codex's plan as the session's plan.
- Context compaction as it starts and finishes, including cancellation or
  failure before completion.
- Command output while the command runs, and the final file changes and
  rich MCP results when a tool finishes.
- A subagent Codex spawns as a child session of its own, with its state,
  for a client that advertises `subagents`; otherwise its tool calls show
  on the session.
- The context used and the window's size each time Codex counts the
  turn's tokens. On v2, a [`token_usage`](protocol.md#token-usage) before the
  turn ends tells the tokens it spent, as Codex counted them during it: input
  with what was read from and written to the cache, output with what was spent
  reasoning, and reasoning.
- The thread's name as the session's title, when it opens and whenever Codex
  renames it. A title the client sets becomes the thread's name.
- As the session's available commands: `compact`, `review`,
  `review-branch` and `review-commit`, which run Codex's operations of the
  same names, and Codex's skills, which reach Codex as its own skills.

## Model and reasoning effort

A session offers the thread's model as the config option `model` (category
`model`) and its reasoning effort as `thought_level` (category
`thought_level`), which the client may change.

- As the session opens, they show what Codex opened the thread with. Once
  Codex lists its models, a `config_option_update` offers those it shows in
  its own picker, and the efforts the model takes; a model that takes no
  choice of effort offers none.
- A change is answered at once and reaches Codex with the next turn the
  session starts, which runs on it, as do the turns after it. A model that
  does not take the effort the session has moves to the model's default
  effort. Once the app server has ended, a change is refused with `-32602`
  and the reason as its `data`.

## Asking the user

Each approval Codex asks — to run a command, change files or widen its
sandbox — reaches the client as `session/request_permission` with the
options allow, always allow and reject. "Always allow" is Codex's own
approval for the rest of the session. A question a tool asks with options
reaches the client as an elicitation form, or as a permission request with
one option per answer, as for Claude Code.

Codex's asynchronous questions reach the same form without stopping work.
They remain answerable after the turn ends. An answer is a user message,
queued after prompts already waiting; it does not interrupt the running turn.
A replayed asynchronous question is history, not a new request to answer.

MCP form elicitations keep their schema and the client's structured answer.
Clients without form support cancel them. URL and device-verification flows
are not supported.

A cancelled turn answers every approval still open, so Codex never waits on
one. Its request to the client is withdrawn with `$/cancel_request`, as is
one still open when Codex settles the approval itself, the turn ends, the
session closes or Codex exits; an answer the client gives after that is
dropped. An approval a session's own app server was asking ends with the
session; it is not asked again in another.

## Signing in

- A session does not open while Codex has no account it needs:
  `session/new`, `session/load` and `session/resume` fail with
  `auth_required` (`-32000`).
- A turn Codex fails as unauthorized is answered with `auth_required`.
- To a client that advertises `clientCapabilities.auth.terminal`, the
  `initialize` response offers terminal login methods: a ChatGPT account in
  the browser, and the same by a device code. The client reruns the
  adapter's program with the method's arguments in a terminal, which runs
  `codex login`.
- `logout` is advertised and signs Codex out.

## Usage limits

Codex's [usage limits](usage-limits.md) are those of the ChatGPT plan it is
signed in to: each limit's windows, such as the five-hour and the weekly
one, by their length, each named after its limit when Codex has several. An
account signed in with an API key has none.

- `usage::read` asks the `codex` it is given, signed in with the directory
  given (`CODEX_HOME`), and fails for a Codex that is not signed in.
- A session tells them, in `_acp-adapter/usage-limits/changed`, each time
  Codex says during a turn that they moved, with Codex's home as the
  account.

## Background work

On v2 a session tells what Codex still runs once a turn is over as its
[background work](acp-extensions.md#background-work-v2):

- A command left running, as the tool call that started it, which stays in
  progress until the command ends. Cancelling a turn leaves its command
  running.
- A subagent at work, and one that finished but left a command running, as
  its child session.
- A turn Codex runs on its own, as unreported work, which
  `session/cancel` interrupts.

The list is told when the session opens, with the end of each turn, and
whenever it changes after one. During a turn it keeps what earlier turns
left, less what has ended since. A Codex that cannot list its commands leaves
the list out, which never means that nothing runs. Work running when the app
server ends unexpectedly can no longer be accounted for.

Closing the session or ending the connection ends the commands Codex still
runs, in the background or in a turn. A Codex that does not end by itself
within a few seconds is killed with the commands still under it. When
acp-adapter itself is terminated, Codex ends its commands as it ends, which
can take it some seconds more. These commands can outlive all this:

- One that detached itself from Codex.
- One under a Codex that does not respond when acp-adapter is terminated.
- One under a Codex that had to be killed, on Windows or where `ps` cannot
  list the processes.

## Idle-session state

ACP v2 hosts can retain and restore the adapter's session-local state with
[checkpoints](acp-extensions.md#idle-session-checkpoints-v2). Restoration
stays within the same agent and account directory, including explicit
configuration and environment overrides. A relative account-directory
setting disables checkpoints; it does not change how the agent runs. A
conversation can be
[moved to another folder](acp-extensions.md#moving-a-conversation-to-another-folder);
`session/list` goes on listing it under the folder it began in, and under the
new one only while it is open.

## Not supported

- Session modes, and its approval policy and sandbox as config options.
- Codex's terminal commands other than those listed above.
- `authenticate`: no login runs inside the ACP connection.
- Prompt suggestions: Codex gives no prediction of the next prompt, so a
  session suggests none.
