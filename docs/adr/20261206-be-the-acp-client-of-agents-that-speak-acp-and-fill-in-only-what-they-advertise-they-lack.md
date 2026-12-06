# Be the ACP client of agents that speak ACP, and fill in only what they advertise they lack

Status: Accepted. Its consequence that the agent's own sign-in is not
offered is superseded by
20261206-sign-agents-that-speak-acp-in-with-their-own-methods-on-a-connection-of-their-own.md,
for the methods the agent runs itself, and by
20261206-offer-the-terminal-sign-ins-an-agent-that-speaks-acp-advertises-as-the-adapter-s-own.md,
for its terminal methods.

## Context

Gemini CLI, OpenCode, Goose and Qwen Code speak ACP themselves, but not the
state acp-adapter holds for every agent
(20261206-hold-the-state-agents-lack-in-the-adapter.md): prompts held and
steered during a turn, permission requests that always close, one way of
titling a session. Passing their ACP through to the client gives the client
none of it, so a client would need a second code path for them. What each of
them can do differs, and changes from release to release.

## Decision

acp-adapter is the ACP client of an agent that speaks ACP, and serves it to
its own client through the shared session like any other agent. What the
agent can do is taken from what it advertises in `initialize`, never from
its name; what it does passes through as it says it, and acp-adapter fills
in only what the shared session needs and the agent's messages lack. The
agent's requests for the client's files and terminals go to the client, as
far as the client offered them.

## Alternatives considered

- Pass the agent's ACP through unchanged. The client gets nothing the agent
  lacks, which is what the adapter exists to give.
- Keep a description of each agent by name. It goes stale with each release
  of the agent, and an agent no one described gets nothing.
- Serve the agent's files and terminals from acp-adapter itself. The agent
  would act on the machine acp-adapter runs on rather than the one the
  client shows the user, without the client knowing.

## Consequences

- One backend serves every agent that speaks ACP; an agent of its own needs
  only its command, and what the client sees of it follows its releases.
- Something an agent does but does not advertise is not offered to clients.
- The agent's own sign-in, which runs inside its ACP connection, is not
  offered to clients.
