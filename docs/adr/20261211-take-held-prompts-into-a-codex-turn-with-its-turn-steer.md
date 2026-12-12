# Take held prompts into a Codex turn with its turn/steer

Status: Accepted. Supersedes the decision of
20261206-steer-codex-the-shared-way-and-leave-its-turn-steer-unused.md that
Codex's `turn/steer` is not used. Its decision that held prompts are steered
into a Codex turn on the shared layer's own account is superseded by
20261212-deliver-a-prompt-sent-during-a-turn-as-the-client-asks-never-by-interrupting.md; Codex is steered only with the
prompts a client sends for the turn in flight.

## Context

The shared layer hands its held prompts to a turn that takes prompts in
(20261211-hand-held-prompts-to-a-running-turn-that-takes-them-in.md). Codex
takes a prompt into the turn in flight only through its app server's
`turn/steer`, which the earlier record left unused because no other agent
could do the same. With the shared layer handing prompts to a running turn,
Codex held every prompt to the end of a long turn, where Codex on its own
would have read it at its next step.

## Decision

A Codex turn of the model's takes prompts in: a prompt the shared layer hands
it is sent to that turn with `turn/steer`, under its prompt id. A prompt
Codex refuses to be steered with, and every prompt handed after it, runs as
the next turn instead.

## Alternatives considered

- Keep holding Codex's prompts to the turn's end. Codex would lag behind
  Claude Code, and behind Codex on its own, for no reason of its own.
- Steer a steering prompt into the turn with `turn/steer` too. Steering
  would then keep the turn for Codex and stop it for Claude Code; a prompt
  that should be read at once is handed already.

## Consequences

- A built-in operation, such as compacting or a review, takes no prompt in,
  and a prompt that names one waits for the turn to end.
- A prompt being steered when its turn is stopped may still be taken by
  Codex, which takes no steer back.
