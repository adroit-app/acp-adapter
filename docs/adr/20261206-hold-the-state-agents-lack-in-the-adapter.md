# Hold the state agents lack in the adapter

Status: Accepted. Its consequence that prompts are written to an agent one at a
time, when the previous turn has ended, is superseded by
20261211-hand-held-prompts-to-a-running-turn-that-takes-them-in.md, itself
superseded by 20261212-deliver-a-prompt-sent-during-a-turn-as-the-client-asks-never-by-interrupting.md, which
also replaces the steering of a running turn with the delivery a client
asks for.

## Context

ACP clients expect things of an agent that many agents do not do
themselves: a prompt sent while the agent works waits its turn and can be
taken back, a resent prompt is not run twice, a turn can be redirected, a
reloaded session shows its history. Claude Code's print mode, for example,
reads a prompt written during a turn only after the turn ends, and offers no
way to list or withdraw it.

## Decision

The adapter keeps that state itself, in one layer shared by every agent: the
prompts waiting for the agent, the permission requests still open, the keys
of prompts already taken, and the steering of a running turn. An agent's
translation only says what the agent did; the shared layer decides what the
client sees.

## Alternatives considered

- Pass prompts to the agent as they come and let it queue them. Once written
  to the agent, a prompt cannot be listed or withdrawn, and each agent would
  queue differently.
- Leave the state to clients. Every client would have to know which agent it
  talks to, which is what the adapter exists to hide.

## Consequences

- Every agent gets the same queue, deduplication and steering, whether or
  not it has them natively.
- Prompts are written to an agent one at a time, when the previous turn has
  ended, so an agent's own mid-turn handling of prompts is not used.
- The state lives as long as the adapter's process; history after a restart
  comes from the agent's own records.
