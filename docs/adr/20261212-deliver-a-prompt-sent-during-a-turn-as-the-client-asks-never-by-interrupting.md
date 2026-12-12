# Deliver a prompt sent during a turn as the client asks, never by interrupting

Status: Accepted. Supersedes
20261211-hand-held-prompts-to-a-running-turn-that-takes-them-in.md, the
decision of 20261211-take-held-prompts-into-a-codex-turn-with-its-turn-steer.md
that held prompts are steered into a Codex turn on the shared layer's own
account, what is left of
20261206-steer-codex-the-shared-way-and-leave-its-turn-steer-unused.md, and
the steering of a running turn that
20261206-hold-the-state-agents-lack-in-the-adapter.md holds in the adapter.

## Context

Steering stopped the turn in flight and ran the steering prompt next. A user
can do the same by hand, cancelling and sending, and the interrupt loses the
work the turn had in flight. Claude Code orders what a user sends during a
turn by a priority instead: a message is taken into the turn at its next
step, or ends the turn there and starts the next one, and neither stops the
tool that runs. Codex takes input into its turn the first way, with
`turn/steer`. Which of these a prompt wants is the user's to say, not the
adapter's to guess; and a prompt the adapter passed on by itself could no
longer be taken back.

## Decision

A prompt sent during a turn carries how it is to be delivered:

- `later`, the default: the adapter holds it until the turn ends.
- `next`: the agent is given it at once and takes it into the turn in
  flight at its next step.
- `now`: the agent is given it at once; the turn ends at its next step and
  a new turn starts with it.

Delivering a prompt never interrupts a turn. An agent that cannot take a
prompt into a running turn is given `next` and `now` prompts as `later`
ones, and each agent advertises which deliveries it honours.

## Alternatives considered

- Keep steering as interrupt-and-run-next, beside the deliveries. It adds
  nothing a client cannot do with `session/cancel`, and loses work.
- Hand held prompts to a turn that would take them in, as before, without
  the client asking. A prompt would leave the queue on the adapter's choice,
  and a client could not keep one for after the turn.
- Let `now` interrupt where the agent cannot end a turn at its next step.
  `now` would lose work on one agent and not on another.

## Consequences

- `_meta.acpAdapter.steer` is gone; clients that sent it get `later`.
- A client that says nothing gets the queue ACP clients expect: what it
  sends during a turn waits for the turn to end.
- A prompt the agent was given and has not taken in stays queued. Changing
  its delivery or removing it takes it back from the agent, which only some
  agents can do; on the others it stays with the agent.
- On Codex, `now` is taken in as `next`: Codex cannot end a turn at its next
  step.
