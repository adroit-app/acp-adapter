# Let translations tell what only ACP v2 can carry

Status: Accepted

## Context

An agent's translation tells what the agent did as ACP v1 updates, and the
shared layer serves them to the v1 and the v2 front alike. The history a
backend hands over when a session opens is a list of v1 updates too.

Some of what the adapter is to tell has no v1 form: a message's own update
by its id, which sets its `_meta` apart from its chunks; terminals the agent
owns and tells the output of; where each turn of a replayed session began
and ended. Background work is the precedent: it is already told in v2's
terms, beside the v1 updates, and only where the v2 front is built.

## Decision

A translation can tell updates in ACP v2's terms beside its v1 updates. The
history a backend hands over when a session opens is a sequence of entries,
each a v1 update, an update only v2 carries, or where a turn began or ended.
The v2 front tells them all; the v1 front tells the v1 updates and passes
over the rest. The v2 path exists only where the v2 front is built.

## Alternatives considered

- Translate everything into v2 and derive v1 from it. Every translation
  would be rewritten, and a program embedding only the v1 front would take
  on the instability of the SDK's v2, which
  20261206-speak-acp-v2-first-and-keep-v1-for-clients-that-only-speak-it.md
  keeps behind a feature.
- Carry what only v2 has in v1 updates' `_meta`, and rebuild it on the v2
  front. v1 clients would receive the adapter's internal encoding, and the
  v2 front would parse the adapter's own output back.
- Tell v1 clients the same through extensions of the adapter's own. v1
  clients would be bound to more of this adapter's extensions, which is what
  speaking v2 first set out to stop.

## Consequences

- What is told on this path reaches v2 clients only; v1 clients see what
  they saw before.
- The shape of an opened session's history changes, which breaks code that
  builds it: every backend, and programs that embed the adapter with
  backends of their own, change with it.
