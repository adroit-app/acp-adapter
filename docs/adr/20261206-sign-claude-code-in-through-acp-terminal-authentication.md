# Sign Claude Code in through ACP terminal authentication

Status: Accepted

## Context

Claude Code signs in with its own interactive login, `claude auth login`,
which opens a browser or asks for a pasted code in a terminal. An ACP client
needs to learn when the agent is not signed in and how to sign it in. ACP v1
offers `auth_required` errors, login methods advertised in `initialize`, and
`logout`. A `terminal` method has the client start the agent's own program
again with the method's arguments, in a terminal, and wait for it to exit.

## Decision

The adapter offers Claude Code's login only as ACP terminal methods: the
client reruns the adapter with a login flag, and the adapter runs
`claude auth login` in that terminal. A Claude Code that is not signed in
turns into `auth_required`, both when a session opens and when a turn fails
for it. `logout` runs `claude auth logout`.

## Alternatives considered

- An `agent` method, where the adapter runs the login itself on
  `authenticate`. The login needs the user at a terminal or a browser the
  adapter cannot show, so the request could only wait for something the
  client cannot see.
- Passing Claude Code's own failure text through as an ordinary error. The
  text tells the user to run `/login` in Claude Code's terminal, which an ACP
  client does not have, and the client could not start its sign-in flow.
- `auth/status` and `auth/status_update` now. They exist in the SDK only
  behind an unstable feature, and the output of `claude auth status` they
  would rest on has not been captured here.

## Consequences

- A client that cannot run a terminal gets no login method and has to tell
  the user to sign Claude Code in themselves.
- Telling a signed-out Claude Code apart rests on what it prints, which it
  does not document; the matching is kept in one pure function with tests,
  so a changed message changes one place.
- Opening a session costs one `claude auth status` run.
