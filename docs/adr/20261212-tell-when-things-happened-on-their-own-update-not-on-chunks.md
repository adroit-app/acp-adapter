# Tell when things happened on their own update, not on chunks

Status: Accepted

## Context

Tool calls say when they started and ended. Prompts, thoughts, compactions
and subagents do not, so a client cannot show when the user asked, how long
the agent thought, when the conversation was compacted or how long a
subagent ran, live or replayed.

A message is told in chunks. On ACP v2 a chunk's `_meta` is the chunk's
own, while the message's own update, by its id, replaces the message's
`_meta` key by key. The history the adapter keeps joins a message's chunks
where their `_meta` is equal, so a time on each chunk would keep them apart.
v1 has no update of a message by its id.

A compaction and a subagent are each told by an update of their own, by
their id, on v1 as on v2, as a tool call is.

## Decision

When something happened is told on its own update, in `_meta.acpAdapter`:
`at` for an instant, `startedAt` and `endedAt` for a span. Each update
repeats every time already known, as v2 replaces `acpAdapter` whole. A time
the agent did not record is left out, not estimated.

- A prompt's `at`, the instant it was taken, and a thought's `startedAt`
  and `endedAt` are told on v2, on the message's update. Chunks carry no
  times. v1 clients get no message times.
- A compaction's and a subagent's `startedAt` and `endedAt` are told on
  their updates on v1 and v2 alike, as tool call times are.

## Alternatives considered

- Put a message's time on each chunk. Its chunks would no longer join, and
  a client would have to choose which chunk's time is the message's.
- Tell v1 clients message times too, on the chunks, since v1 has no update
  of a message by its id. That is the first alternative on v1, kept as an
  extension v1 clients would have to learn.
- Keep compaction and subagent times to v2, like message times. Their
  updates already carry `_meta` on v1, so v1 clients would lose times that
  cost nothing to tell.

## Consequences

- Joining a message's chunks in history is unchanged.
- A message's time comes after its first chunk, and on replay after its
  last; a client shows the message before it knows when it was said.
- A thought replayed from a record of when it was written, not when it
  began, has an end and no start.
- Message times have no v1 form and are told on the path of
  20261212-let-translations-tell-what-only-acp-v2-can-carry.md; compaction
  and subagent times need no such path.
