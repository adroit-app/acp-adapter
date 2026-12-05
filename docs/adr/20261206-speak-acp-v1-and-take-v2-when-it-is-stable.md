# Speak ACP v1, and take v2 when it is stable

Status: Accepted

## Context

ACP v1 is the stable protocol every client speaks. v2 is a draft: in it a
prompt is answered once the agent inserts it into the conversation, and the
client may send prompts while work runs, which the agent holds and inserts
in order, with an `idempotencyKey` to recognise a resent prompt. The SDK
offers v2 only behind an unstable feature that may change in a minor
release.

## Decision

The adapter speaks ACP v1. What v2 makes part of the protocol — held
prompts, keyed resends, insertion as acceptance — the adapter already does
under v1, through `_meta` fields and extension methods. When v2 is stable in
the SDK, the adapter speaks it as a second protocol on the same shared
state, and the v1 extensions remain for v1 clients.

## Alternatives considered

- v2 now, behind the SDK's unstable feature. Clients do not speak it yet, and
  its types may change in any minor release of the SDK.
- v1 without the extensions until v2 arrives. Clients that need a queue or
  safe resends would have nothing to use in the meantime, and the shared
  state v2 needs would not be tested before it is needed.

## Consequences

- The shared layer is written in v2's terms — held, inserted, keyed — so v2
  becomes a second front on it rather than a rewrite.
- A v1 prompt's response still waits for the end of its turn, so a prompt
  held behind another is answered after both turns.
- The extensions are the adapter's own and are documented as such; v2
  replaces them for clients that speak it.
