# Steer Codex the shared way, and leave its turn/steer unused

Status: Superseded. Its decision that `turn/steer` is not used is superseded by
20261211-take-held-prompts-into-a-codex-turn-with-its-turn-steer.md, and
steering by interrupting the turn by
20261212-deliver-a-prompt-sent-during-a-turn-as-the-client-asks-never-by-interrupting.md.

## Context

The shared layer steers a turn for every agent the same way: it interrupts
the turn in flight, waits for it to end, and runs the steering prompt next,
ahead of the held prompts. Codex's app server also has `turn/steer`, which
adds a prompt to the turn in flight without interrupting it. A prompt added
so is part of the conversation at once: it is never held, so it cannot be
listed or withdrawn, and no other agent behind acp-adapter can do the same.

## Decision

A steering prompt to a Codex session goes through the shared layer's
interrupt-and-run-next, like any agent's. `turn/steer` is not used, and no
option to inject into a running turn is offered.

## Alternatives considered

- Steer with `turn/steer`. The prompt would join the turn without losing
  its work, but steering would mean one thing for Codex and another for
  Claude Code, and a client could not tell which it got.
- Offer injecting as a second, explicit kind of prompt beside steering.
  Clients would have to learn an option that works for one agent only; it
  is better added to the shared layer once more than one agent can inject.

## Consequences

- Steering a Codex turn ends it as cancelled, and the work it had not
  finished is lost, as with Claude Code.
- Every prompt reaches Codex through `turn/start`, under its prompt id, so
  the shared layer's keys and history see each one.
