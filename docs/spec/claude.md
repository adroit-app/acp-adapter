# Claude Code

What an ACP client gets from a Claude Code session behind acp-adapter.

## Running

acp-adapter starts the user's own `claude` when a session opens, signed in
as the user signed it in, and keeps it for the session. A Claude Code that
ended is resumed for the next prompt or config change; the conversation
continues. Every `claude` acp-adapter starts — for a session, the sign-in
status, signing in and out, and the usage read — runs with the environment
its configuration sets ([environment.md](environment.md)), in the
configuration directory given (`ClaudeConfig::config_dir`, as
`CLAUDE_CONFIG_DIR`, over the one that environment names), and the
transcripts are read from that directory.

A new session's id is Claude Code's session id, so `claude --resume <id>`
opens the same conversation, and `session/load` with an id of a
conversation Claude Code has — started by acp-adapter or not — replays it
and continues it. `session/fork` of such a conversation, even one still
running in a terminal, replays it under a new id and continues a copy that
Claude Code makes of it, under that id; the conversation forked is never
written to. Until Claude Code has written the copy, a fork that Claude Code
restarts, or that is loaded again through the same adapter, makes the copy
again from the conversation forked. `session/list` lists the conversations Claude Code has in
the folder asked for, or in every folder, most recently active first,
titled by the title Claude Code or the user gave them.

## Prompts

A prompt may carry text, images, links to files and embedded files; the
adapter advertises images and embedded context. A link to a file reaches
Claude Code as its own `@path` mention, which it reads itself; an embedded
file reaches it as its text under its path. A link that is not a file
reaches it as a link.

A link with a PNG, JPEG, GIF or WebP mime type to a regular file whose bytes
are an image of one of those types reaches Claude Code as the image itself,
of the type its bytes show, read when the prompt is sent, up to 5 MB of
base64, the most the Anthropic API takes; it is never resized or
re-encoded. A linked file that is not such an image, cannot be read within a
few seconds or is larger reaches Claude Code as an `@path` mention, as any
linked file does.

Claude Code honours every [delivery](acp-extensions.md#prompts-during-a-turn)
of a prompt sent during a turn, as it orders a message typed in its own
terminal while it works. A `next` prompt is taken in with the results of
the tool that runs; a turn that runs no further tool takes it when it ends.
A `now` prompt ends the turn once that tool finished, and starts its own;
a tool Claude Code has called and not started, as one still waiting for
permission, it declines instead.
A subagent's tools do not count: what the turn takes in goes to the turn
itself. A prompt given to Claude Code and not yet taken in can be withdrawn
or delivered otherwise; one it already took in stays.

A prompt's [context](acp-extensions.md#context-with-a-prompt) reaches
Claude Code in the same user message, after the prompt, each item as a
system reminder of the kind Claude Code adds itself. A loaded or forked
conversation does not replay it as the user's.

A session's [standing instructions](acp-extensions.md#standing-instructions)
are appended to Claude Code's system prompt, each time acp-adapter starts
or resumes its `claude`. A conversation loaded or forked with instructions
follows those, not the ones it was given before.

## What the client sees

- The agent's text and the thinking it writes out, as they stream. Thinking
  Claude Code only counts, without text, shows as a count on the turn's
  usage, not as a thought.
- That Claude Code is thinking, and that it is writing a tool call's input,
  while neither shows yet, as the session's
  [activity](acp-extensions.md#_acp-adaptersessionactivity): with its
  estimate of the thinking's tokens, and with the file and the lines written
  so far.
- Each tool call with an ACP kind, a title, the files it touches and, for
  edits, the change as a diff; then its result. Results that are not prose —
  a command's output, a file's contents, a search listing — show as a fenced
  code block (a file's in its language), so a client that renders text as
  Markdown, as ACP v2 asks, shows them verbatim; prose results such as a
  subagent's report stay Markdown. `rawOutput` keeps the result as Claude
  Code gave it.
- Claude Code's to-do list as the session's plan.
- A subagent's work in a child session of its own, for a client that
  advertises `subagents`; otherwise its tool calls show on the session.
  A subagent running in the background stays running past the call that
  launched it, until it ends; one still running when Claude Code ends, or
  when a loaded conversation's record stops, ends with it, cancelled; one
  Claude Code resumes runs again in the same child session. On v2 it is
  listed in the session's background work as its child session.
  Its end carries the [summary and usage](acp-extensions.md#subagent-reports)
  Claude Code reports for it.
- Context usage as the turn goes on, after each message of the model's once
  the context's size is known, and the turn's cost when it ends. On v2, a
  [`token_usage`](protocol.md#token-usage) before the turn ends tells the
  tokens it spent, as its result counts them: input with what was read from
  and written to the cache, output, and thinking.
- What fills the context window, when the client
  [asks](acp-extensions.md#_acp-adaptersessioncontext): the parts Claude
  Code's `/context` shows, as Claude Code estimates them.
- The MCP servers, and changes to them, when the client
  [asks](acp-extensions.md#_acp-adaptersessionmcp): what Claude Code's `/mcp`
  does in a terminal. Claude Code keeps a server turned on or off for the
  folder, in its own configuration.
- After a turn, the prompt Claude Code predicts the user sends next, as a
  [prompt suggestion](acp.md#what-the-client-sees), to a client that
  advertises `session.promptSuggestions`; Claude Code is asked for
  suggestions only for such a client. It suggests none after some turns,
  such as the first, and none at all when the user turned suggestions off
  in Claude Code's own settings, which is how a user opts out.
- On v2, a loaded or forked conversation's
  [turns](acp-extensions.md#turns-on-replay-v2), as Claude Code recorded
  them: each begins at the prompt that started it, and ends where the
  model last stopped or the user interrupted it, cancelled. A prompt taken
  in during a turn starts none, and an interruption never shows as the
  user's message. A turn whose end Claude Code did not record ends without
  a stop reason.
- Each compaction of the conversation, automatic or by `/compact`: in
  progress while Claude Code compacts, then completed, failed or cancelled,
  with the summary the conversation goes on from. A loaded or forked
  conversation replays its compactions where they happened, and a summary
  never shows as the user's message. A v1 client is told compactions only
  when it advertises `session.compaction`; every v2 client is told them.
- The title Claude Code gives the conversation, or the one the user gave
  it, as the session's title: when a session is loaded and after each turn.
  A title the client sets is recorded as Claude Code records a rename, so
  `claude --resume` shows it too.
- Claude Code's slash commands as the session's available commands: its
  built-in commands, the user's and the project's skills and commands, and
  those of its enabled plugins, each with its description and the input it
  takes. They are offered as soon as the session opens, as found on disk;
  Claude Code's own list replaces them once it gives one.

## Model, effort and permission mode

A session offers the config options `model` (category `model`),
`thought_level` (category `thought_level`) and `mode` (category `mode`),
which the client may change.

- As the session opens, they show the model and permission mode the adapter
  starts Claude Code with — `default` for each it was given none of — and
  Claude Code's model aliases. Once Claude Code answers, the models offered
  are those Claude Code lists, and the model shown is the one it runs: the
  user's choice, or else a listed model other than `default` that stands
  for what Claude Code runs, or else that model under its own id. `default`
  is named after the model it stands for. A `config_option_update` tells
  the client each time what Claude Code says changes them, as at the start
  of a turn.
- The effort level is offered once Claude Code says the one it runs at,
  with the levels the model takes as Claude Code lists them; a model that
  takes none offers none. After a model or effort change takes, the session
  asks Claude Code what it now runs at and shows that, with a
  `config_option_update` when it differs, as when a model change moves the
  effort to one the new model takes; Claude Code is restarted at that
  effort.
- The permission modes offered are Claude Code's `default`, `acceptEdits`,
  `plan`, `dontAsk` and `auto`, and the mode Claude Code is in when it is
  another.
- A change is made by Claude Code, through its own control requests, and
  holds when Claude Code is restarted; the mode Claude Code switches to on
  its own, as when leaving plan mode, holds too. A change Claude Code
  refuses is refused with `-32602` and Claude Code's reason as its `data`,
  and changes nothing.

## Asking the user

Each permission Claude Code asks for reaches the client as
`session/request_permission` with the options allow, always allow and
reject. "Always allow" allows the same command, or for other tools the same
tool, for the rest of the session without asking again.

A question Claude Code asks with options reaches a client that advertises
form elicitation as an `elicitation/create` form, one field per question.
Other clients get its first question as a permission request with one
option per answer.
Either way the question's tool call is titled by its first question and
keeps every question in its `rawInput`; once answered, its `rawOutput` is
`{ "answers": [{ "question", "chosen": [labels], "text"? }] }`, with
`text` holding an answer the user wrote instead of choosing, and its
content says each question and its answer on a line.

A cancelled turn answers every question still open, so Claude Code never
waits on one. Its request to the client is withdrawn with
`$/cancel_request`, as is one still open when the turn ends, the session
closes or Claude Code exits; an answer the client gives after that is
dropped.

## Signing in

acp-adapter uses Claude Code signed in as the user signed it in.

- A session does not open while Claude Code is not signed in:
  `session/new`, `session/load` and `session/resume` fail with
  `auth_required` (`-32000`).
- A turn that fails because the sign-in is missing or expired is answered
  with `auth_required`, not with Claude Code's advice to run `/login`. The
  prompts held behind it stay held; the next prompt sends them first, in
  order. On ACP v1 a prompt resent with the same idempotency key after
  signing in runs again; on ACP v2 the agent took the prompt before the
  turn failed, so a resend with the same key is answered with its
  `messageId`, and running it again takes a new key.
- To a client that advertises `clientCapabilities.auth.terminal`, the
  `initialize` response offers terminal login methods: a Claude
  subscription and an Anthropic Console account. The client reruns the
  adapter's program with the method's arguments in a terminal, which runs
  `claude auth login`.
- `logout` is advertised and runs `claude auth logout`. Sessions already
  open are not closed; their turns fail with `auth_required` once Claude
  Code refuses them.

## Usage limits

Claude Code's [usage limits](usage-limits.md) are those of the Claude plan
it is signed in to: the five-hour window, the weekly one, and the weekly
windows of single models or surfaces, in the order and with the severity
Claude's service gives them. An account without plan limits, such as one
signed in with an API key or through a cloud provider, has none.

- `usage::read` asks the `claude` it is given, signed in with the
  configuration directory given (`CLAUDE_CONFIG_DIR`), and fails for a
  Claude Code that is not signed in.
- A session tells them, in `_acp-adapter/usage-limits/changed`, each time
  Claude Code says during a turn that they moved, with the configuration
  directory the adapter is given as the account.

## Background work

On v2, the adapter reports Claude Code's live background work through ACP's
background snapshots. Foreground completion does not clear detached shell,
agent or watcher work. Paused work and work absent from the native inventory
stay guarded until their terminal notification. Scheduled wakeups whose
lifetime is not exposed remain conservatively guarded for the session's
lifetime. Losing the native process does not clear unresolved work; a
process that ends with nothing running leaves the list empty. Ambient tasks
are retained too: hiding activity does not authorize stopping it.

Work the adapter cannot place on a task is listed as
[unreported work](acp-extensions.md#background-work-v2) until Claude Code is
next idle with an inventory that names only work the adapter tracks. A task
in a state the adapter does not know stays guarded until it ends.

A shell Claude Code runs in the background is a terminal of the session's
own: its tool call points to it, it is listed in the background work while
it runs, and it exits once Claude Code says it ended: with the end of its
output, its exit code when Claude Code wrote one, and
[how it ended and how long it ran](acp-extensions.md#background-terminals-v2). A loaded or forked conversation shows the
shell's tool call, without a terminal.

A shell or a subagent is shown so only when Claude Code ties it to the tool
call that started it. One that no tool call the session showed started, as
an agent a workflow runs, is listed as other work.

Other work Claude Code runs in the background is listed as a
[task](acp-extensions.md#background-work-v2), with when it started as
Claude Code tells it, and what its latest progress report says: the
summary Claude Code or an MCP server gives, the tool it called last and
what it has spent.

A [cancel](acp-extensions.md#background-work-v2) stops Claude Code's turn,
or the one it started of its own accord, such as to answer a background
shell that finished, and drops what it was still to answer. Shells and
subagents in the background run on, and so does the Claude Code process.
Scheduled wakeups stay scheduled. A prompt cancelled while it waits behind a
turn Claude Code started itself does not run either.

Claude Code that keeps running after its turn only for a background
subagent is told by that subagent alone, not as unreported work.

Older Claude Code versions that cannot account for background work leave
it unreported rather than claiming an empty list. The session process is
started with native state notifications enabled, so autonomous work outside
a submitted prompt is guarded as well.

## Idle-session state

ACP v2 hosts can retain and restore the adapter's session-local state with
[checkpoints](acp-extensions.md#idle-session-checkpoints-v2). Restoration
stays within the same agent and account directory, including explicit
configuration and environment overrides. A relative account-directory
setting disables checkpoints; it does not change how the agent runs. With
Claude Code 2.1.223 or newer a conversation can be
[moved to another folder](acp-extensions.md#moving-a-conversation-to-another-folder);
`session/list` goes on listing it under the folder it began in, and under the
new one only while it is open.

## Not supported

- On v1, `session/resume` and `session/close`; on v2,
  what [protocol.md](protocol.md) lists. Session modes on either; the
  permission mode is a config option.
- `authenticate`: no login runs inside the ACP connection.
- `auth/status` and `auth/status_update`.
