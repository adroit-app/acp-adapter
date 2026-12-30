# ACP extensions

acp-adapter defines a few extensions of its own. Most give v1 clients what
ACP v2 makes part of the protocol; the rest add what neither version has.
Clients that do not know them lose nothing: every extension is optional to
use.

| Extension | v1 | v2 |
| --- | --- | --- |
| Prompts held during a turn | served | v2's own held prompts |
| `_meta.idempotencyKey` | served | v2's own `idempotencyKey` |
| `_meta.acpAdapter.delivery` | served | served |
| `_meta.acpAdapter.context` | served | served |
| `_meta.acpAdapter.instructions` on setup | served | served |
| `_acp-adapter/queue/*` | served | served |
| `_meta.acpAdapter.thinkingTokens` | served | served |
| `_meta.acpAdapter.startedAt`, `endedAt` on tool calls, compactions and subagents | served | served |
| `_meta.acpAdapter.summary`, `usage` on a subagent's end | served | served |
| `_meta.acpAdapter.status`, `durationMs` on a background terminal's exit | not served | served |
| `_meta.acpAdapter.at` on user messages | not served | served |
| `_meta.acpAdapter.startedAt`, `endedAt` on thoughts | not served | served |
| `_acp-adapter/usage-limits/changed` | served | served |
| `_acp-adapter/session/activity` | served | served |
| `_acp-adapter/session/idle` | not served | served |
| `_acp-adapter/session/context` | not served | optional |
| `_acp-adapter/session/mcp`, `change` | not served | optional |
| `_meta.acpAdapter.turns`, turns on replay | not served | served |
| `_acp-adapter/session/checkpoint`, `restore` | not served | optional |
| `_acp-adapter/session/tui` | not served | optional |
| `_meta.acpAdapter.permissions` on setup | not served | optional |

These are a format acp-adapter defines for others, so they are described in
full.

## Native launch permissions

An agent that accepts native launch profiles advertises
`_meta.acpAdapter.permissions: 1` in `initialize`. The client must check this
capability before relying on a requested profile. Currently Claude Code and
Codex support it.

`session/new`, `session/resume` and `session/options` accept the profile in
`_meta.acpAdapter.permissions`:

```json
{ "_meta": { "acpAdapter": { "permissions": "read_only" } } }
```

The value is `"default"`, `"read_only"` or an object with one `custom` member.
An absent or null value preserves the backend's configured defaults.
`"default"` explicitly requests those same defaults. Unsupported or malformed
profiles are errors, not a fallback to defaults. Profile validation happens
before a new session identity or native conversation is allocated.

The custom value belongs to the native provider:

```json
{ "custom": { "agent": "claude", "permission_mode": "plan", "disallowed_tools": ["Write"] } }
```

```json
{ "custom": { "agent": "codex", "approval_policy": "on-request", "sandbox_mode": "read-only" } }
```

All shown custom members are required and extra members are rejected.
Claude permission modes are `default`, `acceptEdits`, `plan`, `dontAsk`,
`auto` and `bypassPermissions`; its denied tools use native permission-rule
syntax. Codex approval policies are `untrusted`, `on-failure`, `on-request`
and `never`; its sandbox modes are `read-only`, `workspace-write` and
`danger-full-access`. An empty string leaves that native choice unchanged.
Custom values for another provider are rejected.

Read-only uses each provider's native protections. Claude denies its editing
tools and shell writes in the working directory and any external shared git
directory, requires the native sandbox and disables its unsandboxed retry.
It requires a platform where the native sandbox is available. Codex requests
the native read-only sandbox, including when resuming an existing thread.
These are native launch policies: they do not isolate MCP servers, hooks,
plugins or the entire adapter process, and do not grant pending approvals.
Native policy, account and platform restrictions still apply. Conflicting
opaque permission arguments are rejected when a non-default profile is used.

New and resumed setup responses echo the accepted profile under the same
metadata key. An omitted profile on a live resume retains the live profile;
an explicit different profile is rejected. Across connections, clients retain
and resend the profile with the native session identity. The adapter does not
rewrite the native session's saved policy or account. Native terminal
continuations carry the same launch restrictions; non-default Codex profiles
use a standalone native UI rather than attaching to a shared daemon. Forking with a profile, or
forking a live session that has one, is refused.

An options query uses the requested launch context without creating a
conversation, adding history, connecting MCP servers or changing defaults.

## Prompts during a turn

A client may send `session/prompt` while a turn runs. The prompt says how it
reaches the agent, in `_meta.acpAdapter.delivery`:

- `later`, the default: acp-adapter holds it until the turn ends, and then
  runs it in the order prompts came.
- `next`: the agent is given it at once and takes it into the turn in
  flight at its next step.
- `now`: the agent is given it at once; the turn in flight ends at its next
  step, and a new turn starts with it.

Neither `next` nor `now` interrupts the turn: a tool that runs finishes.
Not every agent honours `next` and `now`: one that does not is given such a
prompt as the delivery it does honour, at worst `later`. `initialize` tells
what each is delivered as, in `_meta.acpAdapter.delivery`:

```json
{ "_meta": { "acpAdapter": { "delivery": { "now": "next", "next": "next", "recall": false } } } }
```

`now` and `next` say what a prompt asking for each is delivered as.
`recall` says whether the agent gives back a prompt it was given and has not
taken in yet.

A prompt is given to the agent once the agent took in the turn's own prompt.
It stays queued until the agent takes it in, and one the turn did not take
runs as the agent's next turn, ahead of the prompts still held. A queued
prompt's request is answered when the turn it ran in ends, with that turn's
stop reason; a prompt dropped before it ran is answered with
`stopReason: "cancelled"`.

`session/cancel` stops the turn in flight and drops every queued prompt,
those given to the agent included. A turn that ends because the agent needs
a sign-in takes the prompts given to it back too: they are held again, and
with every held prompt wait for the next prompt the client sends.

## Turns on replay (v2)

The ACP v2 front advertises `_meta.acpAdapter.turns: 1` in `initialize`. A
replayed session tells its turns as the live session told them: a
`state_update` `running` where a turn began, and `idle` where it ended, with
its stop reason when the agent recorded one. A wait for the user's answer is
no turn boundary and is not replayed. Each boundary says when it happened,
in milliseconds since the epoch, live and replayed alike, when known:

```json
{ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn", "_meta": { "acpAdapter": { "at": 1796489631500 } } }
```

A replayed `state_update` carries no background work; the state told after
the replay does. A session replays the turns it ran while open, and those
its agent's records hold, as each agent's page says.

## `_acp-adapter/session/idle`

The ACP v2 front advertises `_meta.acpAdapter.idle: 1` in `initialize`.
A client can query whether a session has no accepted prompt left to finish
and would run a new one at once:

```json
{ "method": "_acp-adapter/session/idle", "params": { "sessionId": "…" } }
```

```json
{ "idle": true }
```

An accepted prompt that has not ended, an open question, cancellation,
configuration or setup makes the answer false, as does a turn the agent runs
on its own, which `state_update.background` tells as unreported work with the
reason `native_running`, or with a reason this page does not list. Other
background work, such as a command or a subagent left running, does not. While
the list is omitted, a turn the agent runs on its own goes unseen here too. An
idle session is thus not always safe to close, checkpoint or move: only an
empty background list says that nothing runs behind it. A closed or unknown
session is an error. The query reads adapter-owned state without consulting
the native backend or its history, including for a fresh session with no
conversation file and a backend without checkpoints. It returns no permission
grant or checkpoint token.

The answer is a snapshot, not a reservation or permission. A client that
uses it to serialize prompts must invalidate it across newer input. A false
answer need not be followed by a foreground state update: clients can query
again when their work is still waiting.

## `_meta` on `session/prompt`

```json
{
  "_meta": {
    "idempotencyKey": "0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab",
    "acpAdapter": { "delivery": "next" }
  }
}
```

- `idempotencyKey`: a string of 1 to 255 characters identifying one
  submission, as ACP v2's `idempotencyKey`. A prompt sent again with a key
  acp-adapter has seen is not run again: while the first is held or running,
  the resend is answered with it; after it ended, the resend is answered at
  once with how it ended. A key of another type or length is rejected with
  `-32602`. A prompt dropped or failed before the agent took it leaves its
  key unused. Keys are recognised across restarts of acp-adapter for agents
  whose history records the prompt, such as Claude Code.
- `acpAdapter.delivery`: how the prompt reaches the agent when a turn runs,
  as [Prompts during a turn](#prompts-during-a-turn) says: `"now"`,
  `"next"` or `"later"`. Absent or null means `"later"`; any other value is
  rejected with `-32602`. On an idle session every prompt runs at once.
- `acpAdapter.context`: text for the agent that is not the user's message,
  as [Context with a prompt](#context-with-a-prompt) says.

## Context with a prompt

A prompt may carry text for the agent that the user did not write, such as
a reminder or the state of the host, in `_meta.acpAdapter.context`: a list
of strings the agent is given after the prompt's own content.

```json
{ "_meta": { "acpAdapter": { "context": ["The task timeline is empty: record your plan there."] } } }
```

The context is never the user's message: it is not told as one while the
prompt runs, not replayed among the user's messages when the session is
loaded, resumed or forked, and not listed with the queued prompts. A prompt
held or queued during a turn keeps its context, and the agent is given it
with the prompt whenever the prompt reaches it.

An agent that is given context says so in `initialize`, with
`_meta.acpAdapter.context: 1`; each agent's page says how it is given. An
agent that is not, because it has no way to keep the context out of the
user's messages, is given the prompt without it. Absent or null means no
context, empty or blank items are skipped, and any value other than a list
of strings is rejected with `-32602`.

## Standing instructions

A client may give a session instructions that hold for the whole session,
such as how to work inside the host and which of its tools to use, in
`_meta.acpAdapter.instructions` of `session/new`, `session/load`,
`session/resume` or `session/fork`:

```json
{ "_meta": { "acpAdapter": { "instructions": "Keep your plan on the host's timeline with the timeline_tasks tool." } } }
```

They reach the agent through its own channel for instructions, never as a
user message: they are not told, replayed or listed as the user's. An agent
that takes them says where they go in `initialize`, in
`_meta.acpAdapter.instructions`:

```json
{ "_meta": { "acpAdapter": { "instructions": "system_prompt" } } }
```

- `system_prompt`: appended to the agent's own system prompt.
- `developer_message`: given to the model as a developer message, apart
  from the user's messages.

Each agent's page says how it is given them. An agent that does not say
either refuses instructions with `-32602`, so a client can rely on
instructions it sent reaching the agent. Absent, null, empty or blank text
is no instructions; any value other than a string is rejected with
`-32602`. Both are refused before a session opens.

The adapter does not keep a session's instructions beyond the process
that runs it: a client sends them again whenever it loads, resumes or forks
a session. On v2, resuming a session open on the connection keeps the
instructions it was opened with; asking for others is rejected. A native
terminal continuation does not carry them.

## `_acp-adapter/queue/list`

Lists the prompts a session queues, in the order they will run: those given
to the agent first, then those held. Each says the delivery the agent
honours for it.

```json
{ "method": "_acp-adapter/queue/list", "params": { "sessionId": "…" } }
```

```json
{ "prompts": [{ "promptId": "…", "prompt": [{ "type": "text", "text": "…" }], "delivery": "later" }] }
```

## `_acp-adapter/queue/remove`

Withdraws a queued prompt. Its `session/prompt` request is answered with
`stopReason: "cancelled"`.

```json
{ "method": "_acp-adapter/queue/remove", "params": { "sessionId": "…", "promptId": "…" } }
```

```json
{ "removed": true }
```

`removed` is `false` when no queued prompt has that id, as when the agent
already took it in. A prompt given to the agent is taken back from it, and
answered once the agent gave it back; one the agent cannot give back, as
`recall` says, or kept, stays queued and is answered `false`.

## `_acp-adapter/queue/deliver`

Changes how a queued prompt reaches the agent.

```json
{ "method": "_acp-adapter/queue/deliver", "params": { "sessionId": "…", "promptId": "…", "delivery": "now" } }
```

```json
{ "status": "changed" }
```

The delivery is honoured as for `session/prompt`. A held prompt changes at
once, and is given to the agent if it now asks to be and the turn can take
it. A prompt given to the agent is taken back from it and queued again as
asked, answered once the agent gave it back.

- `changed`: the prompt is now delivered as asked.
- `taken`: the agent already took it in, or took it before giving it back.
- `kept`: it was given to an agent that cannot give it back, and stays as it
  was.
- `absent`: no queued prompt has that id.

## `_acp-adapter/queue/changed`

A notification acp-adapter sends whenever a session's queued prompts change,
with the same `prompts` list as `_acp-adapter/queue/list`.

```json
{ "method": "_acp-adapter/queue/changed", "params": { "sessionId": "…", "prompts": [] } }
```

## Thinking tokens

An `agent_thought_chunk` carries only text the agent wrote. When an agent
reports how many tokens a turn spent thinking, each of the turn's
`usage_update`s carries the count so far, whether or not the agent said what
it thought. A v2 resume replays only the latest `usage_update` of each turn.

```json
{ "_meta": { "acpAdapter": { "thinkingTokens": 12 } } }
```

## Times

A tool call, a compaction and a subagent say when they started, and their
final update when they ended, in milliseconds since the epoch. The times are
the agent's own where it records them, so a replayed session shows the same
durations as the live one.

```json
{ "_meta": { "acpAdapter": { "startedAt": 1796489629033, "endedAt": 1796489631500 } } }
```

The final update repeats `startedAt`, as v2 replaces `_meta` keys whole. A
time the agent did not record is left out, as when a replayed compaction
does not say how long it ran, or a subagent ends with its agent.

On v2, each message of the user's says when the agent took it, on its
`user_message`, live and replayed, wherever the agent recorded when:

```json
{ "sessionUpdate": "user_message", "messageId": "…", "_meta": { "acpAdapter": { "at": 1796489629010 } } }
```

On v2, a thought says when it started once it has text, and when it ended,
on its `agent_thought`, live and replayed. A time the agent did not record is
left out, as when a replayed thought shows only when it ended.

```json
{ "sessionUpdate": "agent_thought", "messageId": "…", "_meta": { "acpAdapter": { "startedAt": 1796489629100, "endedAt": 1796489629400 } } }
```

## Subagent reports

When an agent reports what a subagent did as it ends, the subagent's final
`subagent_update` carries it: a short summary and, as far as the agent counts
them, the tokens it used, the tools it called and how long it ran.

```json
{ "_meta": { "acpAdapter": { "summary": "Said hello", "usage": { "totalTokens": 1200, "toolUses": 1, "durationMs": 10000 } } } }
```

## Background terminals (v2)

A terminal the agent owns for a shell it ran in the background exits with
how the agent says it ended, `completed`, `failed`, `stopped` or `killed`,
and how long it ran when the agent says. The exit status carries an exit
code only when the agent recorded one, so a missing code is not success.

```json
{ "_meta": { "acpAdapter": { "status": "completed", "durationMs": 4115 } } }
```

## Usage limits

How much of an account's usage limits is used: the plan's allowance over a
window and when the window starts again, not what a session cost. The shape
is the same whatever the agent, and the library's
[usage limits](usage-limits.md) read gives it too.

```json
{
  "agent": "claude",
  "account": "/home/me/.claude",
  "limits": [
    {
      "label": "5h",
      "window": { "type": "rolling", "minutes": 300 },
      "percent": 42.5,
      "resetsAt": 1796500000000,
      "severity": "normal"
    },
    {
      "label": "Daily requests",
      "window": { "type": "calendar", "period": "day" },
      "percent": 12,
      "amount": { "used": 120, "limit": 1000, "unit": "requests" },
      "severity": "normal"
    }
  ]
}
```

- `agent`: the agent, by the name acp-adapter runs it under (`claude`,
  `codex`, …).
- `account`: which of the agent's logins on this machine the limits are of:
  the directory the agent keeps it in. Absent when it is not known.
- `limits`: in the order the agent gives them. Empty for an account the agent
  puts no limits on, such as one signed in with an API key.
- `label`: what to call the limit, for display.
- `window`: what the limit counts usage over: `rolling` with its length in
  `minutes`, `calendar` with a `period` of `day`, `week` or `month`, or
  `unknown`.
- `percent`: how much of the limit is used, from 0 to 100; above 100 once it
  is passed.
- `amount`: the amount used and allowed, with what is counted, for a limit
  counted in a unit. Absent for a limit the agent gives only as a share.
- `resetsAt`: when the window starts again, in milliseconds since the epoch.
  Absent when the agent does not say.
- `severity`: `normal`, `warning` or `critical`: the agent's own reading
  where it gives one, otherwise graded from `percent`.

## `_acp-adapter/usage-limits/changed`

A notification a session sends whenever its agent reports the account's
usage limits, with every limit the agent reported, which replaces what the
session told before. Which agents report them, and when, is in each agent's
spec; a session whose agent reports none sends none.

```json
{
  "method": "_acp-adapter/usage-limits/changed",
  "params": { "sessionId": "…", "agent": "claude", "account": "/home/me/.claude", "limits": [] }
}
```

## `_acp-adapter/session/activity`

What a session's agent is doing while nothing of it is told yet: thinking,
or writing the input of a tool call it has not made. Each notification tells
the whole current value, which replaces the one before; `null` tells that it
ended. It is not part of the conversation: it is never recorded or replayed.
Which agents tell it is in each agent's spec; a session whose agent does not
sends none.

```json
{ "method": "_acp-adapter/session/activity", "params": { "sessionId": "…", "activity": { "type": "thinking", "startedAt": 1796489629100, "tokens": 350 } } }
```

```json
{ "method": "_acp-adapter/session/activity", "params": { "sessionId": "…", "activity": { "type": "tool_input", "name": "Write", "kind": "edit", "path": "/work/mock.html", "lines": 312, "startedAt": 1796489629100 } } }
```

```json
{ "method": "_acp-adapter/session/activity", "params": { "sessionId": "…", "activity": null } }
```

- `startedAt`: when that thinking or that input began, in milliseconds since
  the epoch.
- `tokens`: how many tokens the thinking took so far, as the agent estimates
  them. Absent when it does not say.
- `name`: the tool, by the agent's name for it.
- `kind`: the ACP tool kind the call itself will have.
- `path`: the file the call touches, as the call itself will locate it.
  Absent until the whole path is written, and for a tool that touches none.
- `lines`: how many lines of the content or the command are written so far.
  Absent until the first, and for a tool that writes neither.

It is told when an activity begins, when its `path` becomes known, and as it
grows at most about once a second. It ends when the text or the tool call
itself is told, when the agent stops, and when the turn ends, fails or is
cancelled; the end is told once, and before the turn is told ended. A
subagent's thinking and tool calls are not told. Thinking whose text is told
as a thought is told here too; the client decides which to show.

## `_acp-adapter/session/context`

What fills a session's context window, where `usage_update` tells only how
full it is. An agent that tells it has `_meta.acpAdapter.contextBreakdown: 1`
in the ACP v2 `initialize`; for another, the method is not found. Currently
Claude Code tells it.

```json
{ "method": "_acp-adapter/session/context", "params": { "sessionId": "…" } }
```

```json
{
  "model": "claude-opus-5-5",
  "used": 45100,
  "size": 200000,
  "parts": [
    {
      "name": "Memory files",
      "tokens": 2100,
      "kind": "used",
      "items": [{ "name": "/work/CLAUDE.md", "source": "Project", "tokens": 2100 }]
    },
    { "name": "Messages", "tokens": 43000, "kind": "used" },
    { "name": "Autocompact buffer", "tokens": 33000, "kind": "reserved" },
    { "name": "Free space", "tokens": 121900, "kind": "free" },
    { "name": "MCP tools (deferred)", "tokens": 9800, "kind": "deferred" }
  ]
}
```

- `model`: the model whose window it is. Absent when the agent does not say.
- `used`, `size`: the tokens in the window, and those it holds.
- `parts`: in the order the agent gives them, each with the agent's `name`
  for it, to show. `kind` is `used` for what is in the window, `free` for the
  room left, `reserved` for room kept for compacting the conversation, and
  `deferred` for what stays outside the window until it is needed, which
  takes none of it.
- `items`: what a part is made of, largest first, each with its `source`
  when it has one, such as the MCP server of a tool. Absent when the agent
  does not say. Their tokens need not add up to the part's.

The numbers are the agent's estimates. The request is answered at any time,
during a turn too, and adds nothing to the conversation; it fails when the
agent does not answer.

## `_acp-adapter/session/mcp`

The MCP servers of a session's agent, and a change to one. An agent that
answers has `_meta.acpAdapter.mcp: 1` in the ACP v2 `initialize`; for
another, the methods are not found. Currently Claude Code answers.

```json
{ "method": "_acp-adapter/session/mcp", "params": { "sessionId": "…" } }
```

```json
{
  "servers": [
    {
      "name": "docs",
      "status": "connected",
      "scope": "project",
      "transport": "stdio",
      "tools": ["search"],
      "actions": ["reconnect", "disable"]
    },
    {
      "name": "tracker",
      "status": "needs_sign_in",
      "scope": "user",
      "transport": "http",
      "actions": ["sign_in", "reconnect", "disable"]
    }
  ]
}
```

- `status`: `connected`, `connecting`, `needs_sign_in`, `failed`, `disabled`,
  or `unknown` for what acp-adapter does not know. `error` says why one
  failed.
- `scope`, `transport`: where the server is configured and how it is reached,
  in the agent's words, to show. Absent when the agent does not say.
- `tools`: the names of the tools it gives the agent. Absent when none.
- `actions`: the changes to offer for it as it stands.

A server's configuration is not told, as it may hold secrets. A server
acp-adapter itself gives the agent is neither told nor changed.

```json
{
  "method": "_acp-adapter/session/mcp/change",
  "params": { "sessionId": "…", "server": "tracker", "action": "sign_in" }
}
```

`action` is `enable`, `disable`, `reconnect`, `sign_in`, `sign_out` or
`finish_sign_in`. The answer comes once the agent made the change, and the
request fails with the agent's reason when it did not. The client lists the
servers again to see how they stand.

`sign_in` answers with a `signInUrl` for the user to open, or without one
when none is needed. The sign-in ends in the user's browser, which is sent
back to an address on the agent's machine; the server connects then. A
browser on another machine cannot open that address: the client hands it
over with `finish_sign_in`, as `callbackUrl`.

Both are answered at any time, during a turn too, and add nothing to the
conversation. Where a change is kept, and whether other sessions follow it,
is the agent's.

## Idle-session checkpoints (v2)

A backend that can bind a checkpoint to its agent and account directory
advertises `_meta.acpAdapter.checkpoint: 1` in `initialize`. Without it,
the checkpoint methods are not supported.

A host may retain adapter-owned session state before stopping an idle
process. The host must first prevent new work and establish that the backend
has no background work: a checkpoint only establishes that no foreground
turn, held prompt, unanswered question or configuration change remains.
The runtime also requires native history that can reopen the conversation.
A newly opened conversation without retained history cannot be checkpointed.
A slow history check does not block other session work; readiness is checked
again against the current session before returning the token.

```json
{ "method": "_acp-adapter/session/checkpoint", "params": { "sessionId": "…" } }
```

```json
{ "checkpoint": "opaque token" }
```

The token contains session permission grants. Store it privately, unchanged,
outside the conversation log. Unsupported or oversized state is refused.

After resuming that conversation, before delivering any prompt, the host
restores the token. The agent, account directory, working directory,
conversation and ACP version must match; only the working directory may
differ, when the host says that it
[moved the conversation](#moving-a-conversation-to-another-folder).

```json
{ "method": "_acp-adapter/session/restore", "params": { "sessionId": "…", "checkpoint": "opaque token" } }
```

The response carries `configOptions` as `session/set_config_option` does.
Restoration waits for the backend's startup configuration before deciding
whether a saved choice is supported. A backend that never becomes ready is
refused within a bounded wait. It succeeds only after the backend accepts every saved configuration choice
and the adapter installs the saved session state. While restoring, new
prompts and configuration or title changes are refused. Closing the session
cancels restoration. A failure after restoration starts closes the session
rather than letting it accept prompts with partially restored settings.
An invalid token is refused before restoration starts.

### Moving a conversation to another folder

A backend whose agent resumes a conversation in another folder than the one
it ran in advertises `_meta.acpAdapter.checkpointMove: 1` beside
`checkpoint`. Codex and Claude Code 2.1.223 or newer do. Without it, a
checkpoint is restored only in the folder it was taken in.

To move a conversation, the host resumes it with the new folder as `cwd` and
restores the token with the folder it was taken in, the absolute path that
session was opened with, as `cwd`:

```json
{ "method": "_acp-adapter/session/restore", "params": { "sessionId": "…", "checkpoint": "opaque token", "cwd": "/scratch" } }
```

A `cwd` that is not the folder the checkpoint was taken in is refused, and so
is a token from another folder without `cwd`. A checkpoint taken after the
move belongs to the new folder.

What the user allowed always is not restored in another folder: the agent
asks again there. Everything else is, the configuration choices among them.
An agent that offers its permission mode as one of them therefore goes on in
the saved mode, also one that asks less. A host that does not want it in the
new folder sets the mode after restoring, before the first prompt.

## Native terminal continuations (v2)

A backend that can resume its conversations in its native terminal interface
advertises `_meta.acpAdapter.tui: 1` in `initialize`. Claude Code and Codex
offer it when their account directory is known and absolute. Other backends
do not advertise it.

```json
{ "method": "_acp-adapter/session/tui", "params": { "sessionId": "…" } }
```

```json
{ "terminal": { "sessionId": "…", "command": "codex", "args": ["resume", "--", "…"], "env": [], "cwd": "/work" } }
```

`terminal` has ACP v1's `terminal/create` request shape. It describes the
command to run on the adapter's machine, with separate arguments, environment
overrides and the session's working directory. It continues the same native
conversation and preserves the current model and effort choices, and Claude
Code's permission mode. It adds no trust bypass or sign-in approval.

The request requires a retained native conversation and an idle session,
without held prompts, unanswered questions, configuration changes or known
background work. Preparation is bounded and does not block other requests.
Changes while native history is checked may invalidate the result; retry
after the session becomes idle. Unsupported backends return method-not-found;
sessions that are not ready return an error rather than a guessed command.

This request neither stops the ACP process nor starts a terminal. The host
must prevent new session work before requesting it, release the ACP writer
before executing the command, and prevent another writer until the native
interface exits. It can then resume the native conversation through ACP.
Restoring an old checkpoint also restores its old agent choices; a host that
retains changes made in the native interface must not overwrite them that way.

The response may contain private arguments and environment values. Keep it
outside conversation logs, agent tools and diagnostic output. Execute the
argument vector directly, without turning it into a shell command string.

## Background work (v2)

Background work uses ACP v2's `state_update.background` complete snapshot.
An omitted list means that the adapter cannot account for background work;
it must not be read as an empty list. Once reporting starts, every state
snapshot keeps the list. If coverage is lost, a conservative unknown-work
item remains until the backend can account for its work again. Checkpoints
are refused while that list is non-empty.

For native work without an announced ACP terminal, tool call or subagent,
the adapter defines these custom ACP background items:

```json
{
  "type": "_acp-adapter/task",
  "taskId": "native-task",
  "runId": "native-run",
  "taskType": "mcp_task",
  "description": "Index the docs",
  "progress": {
    "summary": "Indexed 3 of 9 files",
    "lastTool": "Read",
    "usage": { "totalTokens": 10587, "toolUses": 4, "durationMs": 9760 }
  },
  "_meta": { "acpAdapter": { "startedAt": 1796489629033 } }
}
```

`taskId` identifies the backend's task. `runId`, `taskType` and `description`
are optional, supplied when the backend knows them; `runId` distinguishes
successive runs of one task. These ids do not name ACP sessions or terminals.

`_meta.acpAdapter.startedAt` is when the run started, in milliseconds since
the epoch, when the backend says so; it is absent when the adapter did not
see the run start. An item leaves the list when its run ends, so it carries
no end.

`progress` is what the backend last said the run is doing, replaced whole
by each later report and absent until the first. Each of its fields is
optional: `summary` is a one-line status, `lastTool` the tool the run called
last, and `usage` what the run has spent so far, as far as the backend
counts it.

```json
{ "type": "_acp-adapter/unreported-work", "reason": "native_running" }
```

This item means that work was observed but the adapter cannot account for
its lifetime. Hosts must preserve the session until the backend supplies a
complete safe snapshot or the user explicitly ends it. A list holds at most
one. `reason` says why:

- `native_running`: the backend runs a turn nobody prompted, or says it is
  running outside a turn while it lists no task.
- `uncertain`: the adapter lost track of the backend's work, as when a frame
  could not be read, work was scheduled for later, or the backend's process
  ended while work was known. While the backend runs a turn nobody prompted,
  `native_running` is told instead; once that turn ends, the next snapshot
  tells `uncertain` if it still holds.
- `coverage_lost`: the backend reported work before and can no longer
  account for any, as when its process ended.

A host that does not know a reason treats the item as it would without one.

`session/cancel` while no turn runs stops what the agent runs that the list
only tells as unreported work, and leaves the work the list names. The item
leaves the list once the agent says it stopped. Where the adapter lost track
of work, as with `uncertain` and `coverage_lost`, there may be nothing it can
stop, and the item stays: only closing the session is sure to end that work.
