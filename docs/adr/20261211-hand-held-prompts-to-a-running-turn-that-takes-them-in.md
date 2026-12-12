# Hand held prompts to a running turn that takes them in

Status: Superseded by
20261212-deliver-a-prompt-sent-during-a-turn-as-the-client-asks-never-by-interrupting.md. Superseded the consequence of
20261206-hold-the-state-agents-lack-in-the-adapter.md that prompts are
written to an agent one at a time, when the previous turn has ended.

## Context

Claude Code takes a message written while one of its tools runs into the
turn in flight, with that tool's results, as it takes a message typed in its
own terminal. Holding every prompt until the turn ends kept a correction or
an addition from the agent for the rest of a long turn, where Claude Code on
its own would have read it a step or two later.

## Decision

The shared layer still holds the prompts sent during a turn. When an agent's
translation says the turn in flight would take a prompt in at its next step,
the layer hands it the held prompts there and then; an agent that never says
so gets them when the turn ends, as before.

## Alternatives considered

- Write each prompt to the agent the moment it comes. The prompt would leave
  the queue at once, and could not be withdrawn for however long the turn
  runs before its next step.
- Leave the queue to the agent. Prompts could not be listed or withdrawn,
  and each agent would queue differently.

## Consequences

- A prompt handed to the agent can no longer be withdrawn; the window is the
  rest of the step the agent is in.
- Prompts the turn did not take run as the agent's next turn, by the agent's
  own doing; cancelling or steering takes them back from the agent first.
- A turn holds the prompts it took in, and its end answers them with it.
