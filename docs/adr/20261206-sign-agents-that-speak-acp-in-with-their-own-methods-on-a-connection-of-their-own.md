# Sign agents that speak ACP in with their own methods, on a connection of their own

Status: Accepted. Supersedes the consequence of
20261206-be-the-acp-client-of-agents-that-speak-acp-and-fill-in-only-what-they-advertise-they-lack.md
that the agent's own sign-in is not offered to clients.

## Context

Gemini CLI and agents like it refuse to open a session until they are
signed in, and sign in only through methods of their own, run inside their
ACP connection with `authenticate`. acp-adapter runs such an agent anew for
each session, after the client has asked for it, so there is no connection
of the agent's on which the client's `authenticate` could run before the
session opens. Without one, a client behind acp-adapter cannot sign such an
agent in at all.

Such an agent keeps part of a sign-in where its next process finds it, such
as the method chosen and a browser login's credentials, and part only for
the connection it ran on, such as an API key the client sent along.

## Decision

The agent methods an agent advertises are offered to the client as the
adapter's own. A client's `authenticate` with one of them starts the agent
on a connection of its own, runs `authenticate` there with what the client
sent, answers as the agent did, and ends it. The adapter keeps that sign-in,
and sends it again on a session's connection only when the agent refuses to
open the session as not signed in, once, before asking again.

## Alternatives considered

- Send the sign-in on every session's connection before opening it.
  Running it is the sign-in itself: an agent that starts it over each time
  asks the user again for every session.
- Keep one agent process for every session, so `authenticate` runs where
  the sessions do. A process ending takes every session with it, and the
  agent's state of one session leaks into the others.
- Keep not offering the agent's methods, and leave signing in to the user
  outside the client. The client cannot sign in the agents that refuse
  every session until they are signed in.

## Consequences

- A client signs such an agent in through acp-adapter as it would talk to
  the agent directly, whichever part of the sign-in the agent keeps.
- What the client sent with a sign-in, a key among it, stays in the
  adapter's memory until it signs out or ends.
- A session of an agent that keeps nothing beyond its connection signs in
  once more, and may ask the user again.
- Signing in starts the agent once more, and may wait as long as the user
  takes to finish it.
