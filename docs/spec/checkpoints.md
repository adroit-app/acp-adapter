# Retaining an idle session

The library can checkpoint the state acp-adapter owns for an idle session
and restore it after the agent's conversation is resumed. A checkpoint
retains the session's permission grants, accepted prompt keys, title and
configuration choices. It is bound to that conversation and cannot be
restored onto a different session, another ACP version or over work in flight.
A restoration can leave the permission grants out
(`Restoration::without_grants`), for a conversation that goes on in another
folder.

A checkpoint is opaque to its owner: retain it and return it unchanged.
It contains session permission grants and must be kept private. A restoration
plan supplies the configuration choices the agent must accept before adapter
state is installed and another prompt is delivered. An unsupported
checkpoint or configuration is refused rather than silently reset.

A checkpoint does not establish that the backend has no background work.
The embedding host must establish that separately before stopping its process.
