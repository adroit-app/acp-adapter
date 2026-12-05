# Speak ACP v2 first, and keep v1 for clients that only speak it

Status: Accepted. Supersedes 20261206-speak-acp-v1-and-take-v2-when-it-is-stable.md.

## Context

acp-adapter is to sit under a host that hands one session to many windows.
Such a host needs a prompt answered when the agent inserts it, a resent
prompt recognised by its key, and the session's foreground state reported
as it changes. ACP v2 carries all three in the protocol: the
`session/prompt` response at insertion, `idempotencyKey`, and
`state_update`. Under v1 they exist only as acp-adapter's own `_meta`
fields and extension methods, so every host and window would be bound to
this adapter's extensions. Clients such as Zed still speak only v1.

The Rust SDK, `agent-client-protocol` 5.6.1, serves v2 only behind its
`unstable_protocol_v2` feature, which may change in any minor release.

## Decision

acp-adapter speaks ACP v2 as its primary protocol and keeps v1 for clients
that only speak v1, choosing per connection from the client's
`initialize`. Both fronts sit on the same shared session state. The SDK and
its schema are pinned to exact versions, and the v2 front is behind a cargo
feature of acp-adapter, so a program that embeds only the v1 front does not
take on the SDK's v2 instability. acp-adapter states which ACP revision it
speaks, derived from the pinned schema version.

## Alternatives considered

- v1 only, with acp-adapter's extensions, until the SDK's v2 is stable. The
  host and its windows would be built on extensions that v2 replaces, and
  would have to be rebuilt when v2 arrives.
- v2 only. Clients that speak only v1 could no longer use acp-adapter.
- v2 without an exact pin. Any SDK release could change the v2 wire or API
  under a running host and its windows without anyone choosing to.

## Consequences

- Moving to a new SDK release is a deliberate step that moves acp-adapter,
  the programs embedding it and the hosts serving it together.
- Programs of different revisions run side by side while they are updated;
  the revision acp-adapter states lets each side tell which it is talking
  to.
- The v1 extensions remain for v1 clients only; on v2 the protocol's own
  fields take their place, except where v2 has no equivalent.
