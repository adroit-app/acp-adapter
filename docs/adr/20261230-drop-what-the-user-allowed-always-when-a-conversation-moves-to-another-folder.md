# Drop what the user allowed always when a conversation moves to another folder

Status: Accepted

## Context

A client may resume a conversation in another folder than the one it began
in, such as a scratch conversation that turned into work on a repository. Its
checkpoint carries what the user allowed always, and the user allowed it with
the first folder in view.

## Decision

A checkpoint can be restored in another folder when the client says that it
moved the conversation, and what the user allowed always is then left out.

## Alternatives considered

- Refuse a checkpoint in another folder. The conversation then moves without
  its accepted prompt keys and choices, or not at all.
- Restore the grants too. A command allowed in a scratch folder would run
  unasked in a repository the user never allowed it in.
- Tell a move from the differing folders alone. A client that resumed in the
  wrong folder by mistake would lose the grants instead of an error.

## Consequences

- The user is asked again in the new folder.
- Moving a conversation back does not bring the grants back.
