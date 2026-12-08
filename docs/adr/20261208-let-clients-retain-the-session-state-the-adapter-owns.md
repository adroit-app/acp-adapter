# Let clients retain the session state the adapter owns

Status: Accepted

## Context

An embedding host may stop an idle agent and later resume its conversation.
The agent's history does not retain the adapter's session permission grants
or every agent's accepted prompt keys.

## Decision

Let the client retain an opaque checkpoint of adapter-owned session state
and restore it onto the same conversation.

## Alternatives considered

- Trust the agent's history alone. Adapter-owned grants and state are lost.
- Have the adapter choose a state directory. The embedding client owns the
  conversation's storage and lifetime.

## Consequences

- Checkpoints carry permission grants and require private storage.
- Restoring a checkpoint must not move those grants to another conversation.
