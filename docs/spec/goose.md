# Goose

What an ACP client gets from a Goose session behind acp-adapter, with
`acp-adapter goose` or `acp_adapter::goose::adapter`.

Goose speaks ACP itself (`goose acp`), so it runs on the backend for agents
that do, and everything [acp.md](acp.md) promises holds for it. This page
says what that comes to for Goose 1.60, and what is Goose's own.

## Running

acp-adapter runs the user's own `goose acp`, with the user's Goose
configuration, once to read what it advertises and then once for each
session. Arguments after `--` go to Goose after `acp`, such as
`--with-builtin developer`. Every `goose` acp-adapter starts, `goose
configure` included, runs with the environment its configuration sets
([environment.md](environment.md)).

## What Goose advertises

Goose advertises, and the client is offered:

- `session/load`: a session Goose has, replayed with Goose's own message
  ids, then continued.
- `session/list`: Goose's sessions.
- Images and embedded context in prompts, so a prompt's link to an image
  file reaches Goose as the image ([acp.md](acp.md)).

Goose does not advertise signing out, so `logout` is not offered. Goose's
session deletion and closing are not offered either.

## What the client sees

- Goose's text and tool calls as Goose sends them, each tool call titled by
  Goose with its tool and what it acts on.
- Every message chunk under Goose's own message id, or one acp-adapter
  assigns where Goose gives none.
- The title Goose gives the session, which replaces the title taken from the
  first prompt.
- The context used and the window's size, as Goose reports them.

## Asking the user

Each tool call Goose asks to run reaches the client as
`session/request_permission` with Goose's options: allow, always allow,
reject and always reject. "Always" is Goose's own. Goose does its own file
and shell work, so it does not use the client's files or terminals.

## Setting up

Goose has no account to sign in to: it works once a provider is configured.
A Goose with none refuses to open a session, and the client is answered
`auth_required` (`-32000`) with a message saying to run `goose configure`,
in place of Goose's internal error.

`acp-adapter goose` offers one terminal login method, which runs
`goose configure` in the terminal: `acp-adapter goose --login`. Goose's own
sign-in method, which runs inside its ACP connection, is not offered.

## Not supported

What [acp.md](acp.md) does not support, and Goose's extensions to ACP:
recipes, its own notifications and requests, and its session deletion and
closing.
