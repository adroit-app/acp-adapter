# Replay a session's turns as the state updates told live

Status: Accepted

## Context

On ACP v2 a session tells `state_update` as its turns run: `running` when a
turn starts and `idle`, with the stop reason, when it ends. A client draws a
live conversation as turns from those updates. A replayed session tells only
what was said, so the same conversation, reopened, is one undivided run: the
client cannot tell where a turn ended, why, or how long it took.

The adapter's own history of a session keeps only what was said. The
agents' records hold more: Claude Code's transcript records each prompt and
how long a turn took when it ends, and a Codex thread is made of turns, each
with its id, its times and how it ended.

## Decision

A session's history keeps where each turn began and ended: when, and why it
ended where that is known. Each agent's translation reports the turns its
agent's records hold.

On v2, a replay tells them as the live session told them: `state_update`
`running` where a turn began and `idle`, with the stop reason when known,
where it ended. Each carries when it happened in `_meta.acpAdapter.at`, live
and replayed alike. A replayed update carries no background work, which
belongs to the session as it is now and is told after the replay. A wait
for the user's answer is not part of the history.

An adapter that replays turns advertises `_meta.acpAdapter.turns` in
`initialize`. v1 replays no turns.

## Alternatives considered

- Mark a turn in its first prompt's `_meta`. A turn's end and its stop reason
  belong to no message, so they would need a mark of their own, and a client
  would build turns one way live and another on replay.
- A notification of the adapter's own for turn boundaries. Clients would
  handle the same fact in two shapes, where v2 already has one.
- Leave clients to infer turns from prompts. Nothing says when or why a turn
  ended, and a prompt taken into a running turn starts none.

## Consequences

- A client draws a replayed session with the code that draws a live one.
- A client tells a replay without turns from an adapter that keeps none by
  the capability, not by their absence.
- A turn replays only as far as the agent recorded it: an end the agent did
  not say the reason for replays without a stop reason.
- Between the replay and the state told after it, a client that reads a
  missing background as none shows none.
- History carries updates v1 cannot, which takes the path of
  20261212-let-translations-tell-what-only-acp-v2-can-carry.md.
- v1 clients see a replayed session as one run, as before.
