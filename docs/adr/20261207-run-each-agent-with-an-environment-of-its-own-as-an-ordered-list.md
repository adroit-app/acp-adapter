# Run each agent with an environment of its own, as an ordered list

Status: Accepted

## Context

A program embedding acp-adapter may set up the same agent more than once,
each set-up signed in to an account of its own. Agents choose their account,
their settings and their service by environment variables, such as Claude
Code's `CLAUDE_CONFIG_DIR` and Codex's `CODEX_HOME`, and the adapter starts an
agent's program many times for one set-up: for each session, for one-off
requests, to ask whether it is signed in, to sign it in and to read its usage
limits. A variable that reaches only some of those starts signs the user in
to one account and runs sessions in another.

Environment variables are strings of the operating system: on Unix a path in
one need not be UTF-8. Setting the same variable twice is meaningful to a
process: the later value wins.

## Decision

Every agent's configuration carries an environment of its own: variables set
over the environment the adapter inherits, as an ordered list of pairs of
operating-system strings, a later pair winning over an earlier one of the
same name. acp-adapter sets it on every process it starts for that
configuration, the sign-in included. A setting the configuration names a
field for, such as a configuration directory, wins over the same variable in
the list, and the list wins over what is inherited.

## Alternatives considered

- A map of UTF-8 strings, as ACP's terminal sign-in methods carry. It cannot
  hold a path that is not UTF-8, and it loses the order in which a program
  composed the variables, so which of two sources wins would be the map's
  to decide.
- A sorted map of operating-system strings. It keeps every value, but still
  decides between two settings of one name by itself rather than by the
  order the program gave them.
- Leave the environment to the program embedding the adapter, set on its
  own process. Every set-up in one program would share it, and set-ups
  signed in to different accounts could not run side by side.

## Consequences

- Each configuration of an agent can run in an account of its own, side by
  side with others in the same program.
- A name given twice is not an error; the program embedding the adapter
  decides which wins by the order it gives them.
- Every process the adapter starts for an agent has to take the environment,
  so a new way of starting one has to as well.
- Where the adapter reads an agent's files itself, it looks for them where
  the agent's own environment says, not only where the adapter's does.
