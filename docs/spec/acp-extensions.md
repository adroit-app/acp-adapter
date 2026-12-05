# ACP extensions

acp-adapter defines a few extensions of its own. Most give v1 clients what
ACP v2 makes part of the protocol; the rest add what neither version has.
Clients that do not know them lose nothing: every extension is optional to
use.

| Extension | v1 | v2 |
| --- | --- | --- |
| Prompts held during a turn | served | v2's own held prompts |
| `_meta.idempotencyKey` | served | v2's own `idempotencyKey` |
| `_meta.acpAdapter.steer` | served | served |
| `_acp-adapter/queue/*` | served | served |
| `_meta.acpAdapter.thinkingTokens` | served | served |
| `_meta.acpAdapter.startedAt`, `endedAt` on tool calls | served | served |

These are a format acp-adapter defines for others, so they are described in
full.

## Prompts during a turn

A client may send `session/prompt` while a turn runs. acp-adapter holds the
prompt and gives it to the agent when the turn ends, in the order prompts
came. A held prompt's request is answered when its own turn ends, with that
turn's stop reason; a prompt dropped before it ran is answered with
`stopReason: "cancelled"`.

`session/cancel` stops the turn in flight and drops every held prompt.

## `_meta` on `session/prompt`

```json
{
  "_meta": {
    "idempotencyKey": "0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab",
    "acpAdapter": { "steer": true }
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
- `acpAdapter.steer`: `true` stops the turn in flight and runs this prompt
  next, ahead of the held prompts. The interrupted turn is answered with
  `stopReason: "cancelled"`. On an idle session it is an ordinary prompt.

## `_acp-adapter/queue/list`

Lists the prompts a session holds, in the order they will run.

```json
{ "method": "_acp-adapter/queue/list", "params": { "sessionId": "…" } }
```

```json
{ "prompts": [{ "promptId": "…", "prompt": [{ "type": "text", "text": "…" }] }] }
```

## `_acp-adapter/queue/remove`

Withdraws a held prompt. Its `session/prompt` request is answered with
`stopReason: "cancelled"`.

```json
{ "method": "_acp-adapter/queue/remove", "params": { "sessionId": "…", "promptId": "…" } }
```

```json
{ "removed": true }
```

`removed` is `false` when no held prompt has that id, as when the agent
already took it.

## `_acp-adapter/queue/changed`

A notification acp-adapter sends whenever a session's held prompts change,
with the same `prompts` list as `_acp-adapter/queue/list`.

```json
{ "method": "_acp-adapter/queue/changed", "params": { "sessionId": "…", "prompts": [] } }
```

## Thinking tokens

An `agent_thought_chunk` carries only text the agent wrote. When an agent
reports how many tokens a turn spent thinking, the turn's `usage_update`
carries the count, whether or not the agent said what it thought:

```json
{ "_meta": { "acpAdapter": { "thinkingTokens": 12 } } }
```

## Tool call times

A tool call says when it started, and its final update when it ended, in
milliseconds since the epoch. The times are the agent's own where it records
them, so a replayed session shows the same durations as the live one.

```json
{ "_meta": { "acpAdapter": { "startedAt": 1796489629033, "endedAt": 1796489631500 } } }
```

The final update repeats `startedAt`, as v2 replaces `_meta` keys whole.
