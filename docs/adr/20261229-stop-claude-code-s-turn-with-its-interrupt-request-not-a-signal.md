# Stop Claude Code's turn with its interrupt request, not a signal

Status: Accepted

## Context

A cancelled turn was stopped with SIGINT. Claude Code in print mode ends on
it, along with every shell and subagent it ran in the background, and does
not say that it is idle first. The adapter could then no longer tell whether
work had outlived the process, so the session listed unreported work for the
rest of its life, after an ordinary cancel.

Claude Code also starts turns of its own, as when a background shell
finishes. A signal could stop such a turn only by ending the background work
the user left running.

Claude Code takes an `interrupt` control request on its input, which stops
the turn and leaves the process.

## Decision

The adapter stops Claude Code's turn, whoever started it, with the
`interrupt` control request. An interrupt spares the work in the background:
the adapter declares to Claude Code that background tasks are stopped one by
one, without which an interrupt ends every background subagent.

## Alternatives considered

- Keep the signal, and take a clean exit after it as proof that nothing runs.
  The false report would go, but each cancel would still end the background
  work, and a turn Claude Code started itself could not be stopped alone.
- Interrupt without the declaration. A cancel would then end subagents the
  user left running but not shells.

## Consequences

- Claude Code keeps running across a cancel, and with it the account of what
  runs in the background.
- A cancel no longer ends background shells and subagents. Until the adapter
  offers to stop a single one, they end by themselves, when Claude Code is
  asked to stop them, or with the session.
- A Claude Code too stuck to read its input is stopped only by closing the
  session.
