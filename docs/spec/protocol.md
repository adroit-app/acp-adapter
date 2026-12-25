# ACP versions

acp-adapter speaks ACP v2, and ACP v1 to clients that ask for it. Each
connection speaks the version the client's `initialize` asks for: v2 or
newer gets v2, anything else gets v1. Both serve the same sessions.

## The revision

ACP v2 is in Preview, so "v2" alone does not say what goes on the wire.
Every `initialize` response says what this build speaks under
`_meta.acpAdapter.acp`:

```json
{ "_meta": { "acpAdapter": { "acp": { "protocols": [2, 1], "v2Revision": "1.26.1", "sdk": "5.10.0" } } } }
```

- `protocols`: the ACP versions served, highest first.
- `v2Revision`: the version of the ACP schema that defines this build's v2
  messages. Two programs with the same `v2Revision` speak the same v2.
  Absent when the build does not serve v2.
- `sdk`: the version of the ACP SDK the build is made with.

The library states the same through `acp_adapter::acp_revision()`.

## What v2 does here

- `session/prompt` is answered when the agent takes the prompt into the
  conversation, with the message id it was taken as; the same id names the
  `user_message` update that tells the prompt's content. A prompt sent while
  a turn runs reaches the agent as its
  [delivery](acp-extensions.md#prompts-during-a-turn) asks: held until the
  turn ends by default, or given to the agent at once. A prompt taken into a
  turn is answered and told as it is taken, while the turn goes on.
- The session tells `state_update` as its foreground work changes:
  `running` when a turn starts, `requires_action` while the agent waits on
  the user's answer, and `idle` with the stop reason when the turn ends. A
  turn that fails ends `idle` with the `error` stop reason; one that needed a
  sign-in carries `auth_required` (`-32000`) as that error.
- `idempotencyKey` recognises a resent prompt: it is answered with the
  message id the first was taken as, and runs once.
- `session/cancel` drops held prompts, which are answered `-32800`, and
  stops the turn, which ends `idle` with `cancelled`. Between turns it stops
  [work the agent cannot name](acp-extensions.md#background-work-v2).
- `session/close` does the same and ends the session; its turn ends at
  once. It is answered once the session's agent has ended, or after a few
  seconds when the agent does not end. Closing a session still opening stops
  it opening, and the request that opened it is answered `-32800`.
- `session/resume` opens a session the agent has a history of. With
  `replayFrom: start`, the history is replayed first and ends with
  `replay_complete`; a session already open on the connection replays what
  it said since it opened, with the chunks of each message joined. Any
  other cursor is refused with `-32602`. The replay tells where each turn
  began and ended (see [Turns on replay](acp-extensions.md#turns-on-replay-v2)).
  The session is then told its current state, as its last turn ended.
- `session/list` lists the sessions open on this connection, with their
  titles, and, for an agent that keeps its own sessions, the sessions it
  has a history of after them.
- A session still opening when the connection ends stops opening. The agents
  of the open ones end before the program does, within the same few seconds.
- An agent that takes the client's MCP servers is advertised as running
  them over stdio (`session.mcp.stdio`), as v1 assumes of every agent;
  whether an agent takes them is in its spec. Each server a session is
  opened with reaches such an agent, including one whose arguments,
  environment or headers are left out because they are empty.
- `auth/logout` signs the agent out when the agent can.

The extensions in [acp-extensions.md](acp-extensions.md) that v2 has no
equivalent for are served on v2 too.

## Titles

On either version, a session is titled as soon as its first prompt is taken,
by the first line of the prompt, and the title is told in a
`session_info_update` whenever it changes. A title the agent gives the
conversation replaces it. `session/set_title` sets the title for an agent
that keeps titles, and is advertised as `sessionCapabilities.title` for
one; from then on the user's title wins over the agent's, and the agent keeps
it for `session/load`, `session/resume` and `session/list`. The session need
not be open; one the agent does not have is refused with `-32002`.

## Token usage

On v2, for an agent that counts them, the tokens a turn spent are told in one
`token_usage` update before the `state_update` that ends the turn. It covers
every model call the agent counts for the turn, so it names no model. A
replay does not tell it again. A v1 client is not told.

## Forking

On either version, `session/fork` opens a new session with a copy of a
session's conversation, for an agent that forks; it is advertised as the
session `fork` capability for one, and whether an agent forks is in its
spec. The session forked is left as it is, whether it is open on this
connection, running elsewhere or not running at all: the copy has an id of
its own, given in the answer, and goes on apart from it. Once the fork is
answered, the copy's history is replayed under the new id, as
`session/load` replays it; on v2 the replay ends with `replay_complete`,
and the session is then told it is idle. The whole session is copied. An
agent that does not fork refuses `session/fork` with `-32601`.

## Config options

On either version, a session offers the config options its agent has, in
the `session/new`, `session/load`, `session/resume` and `session/fork`
responses; which an agent has is in its spec. `session/set_config_option`
sets one through the
agent and is answered with every option as it then stands. An option the
session does not offer, or a value the option does not list, is refused
with `-32602`, as is a change the agent refuses. An option the agent
changes on its own is told as a `config_option_update`.

## Signing in

On either version, `initialize` offers the agent's sign-in methods: a
method the agent runs itself to every client, and a terminal method to a
client that advertises terminal logins. `authenticate` on v1 and
`auth/login` on v2 sign the agent in with a method it runs itself, and are
answered as the agent answered; any other method is refused with `-32602`.

## Not served on v2

`session/delete` and the draft features beyond the v2 baseline, but for
`session/set_title` and `session/fork`.
