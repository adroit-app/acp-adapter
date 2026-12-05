# Speak ACP v1, and take v2 when it is stable

Status: Superseded by 20261206-speak-acp-v2-first-and-keep-v1-for-clients-that-only-speak-it.md

## Context

ACP v1 is the stable protocol every client speaks. v2 is in Preview: ready
to build on but not frozen. In v2 a prompt is answered once the agent
inserts it into the conversation, the client may send prompts while work
runs and the agent holds them, an `idempotencyKey` recognises a resent
prompt, and `state_update` reports when work runs and when it is idle.

The Rust SDK, `agent-client-protocol` 5.6.1, serves v2 only behind its
`unstable_protocol_v2` feature. Everything that feature enables — the `v2`
module, `Agent.v2()`, the router that serves v1 and v2 on one connection —
may change in any minor release, outside semver.

## Decision

acp-adapter speaks ACP v1 now. What v2 makes part of the protocol — held
prompts, keyed resends, insertion as acceptance — acp-adapter already does
under v1, offered through `_meta` fields and extension methods. When the SDK
serves v2 without the unstable feature, acp-adapter serves v2 beside v1, as
a second front on the same shared session state.

## Alternatives considered

- Serve v2 now through the unstable feature. Every minor release of the SDK
  could break the build or the protocol, and a library other programs embed
  would pass that instability on to them.
- v1 without the extensions until v2 arrives. Clients that need a queue or
  safe resends would have nothing to use in the meantime, and the shared
  state v2 needs would not be tested before it is needed.

## Consequences

- The shared session is written in v2's terms — held, taken, keyed — so v2
  needs a new front, not a new state machine.
- A v1 prompt's response still waits for the end of its turn, so a prompt
  held behind another is answered after both turns.
- The extensions are acp-adapter's own; v2 replaces them for clients that
  speak it, and they remain for v1 clients.
