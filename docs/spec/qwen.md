# Qwen Code

What an ACP client gets from Qwen Code behind acp-adapter, with
`acp-adapter qwen` or `acp_adapter::qwen::adapter`.

Qwen Code speaks ACP itself, so it runs behind the adapter as every agent
that speaks ACP does ([acp.md](acp.md)): what it can do is read from what
it advertises, and the rest of this page is what Qwen Code 0.28.7
advertises and does, as that page applies to it.

## Running

acp-adapter runs the user's own `qwen` in its ACP mode (`qwen --acp`),
with the user's Qwen Code settings, signed in as the user signed it in.
Arguments after `--` reach Qwen Code after `--acp`, such as `--model`.
Every `qwen` acp-adapter starts, its terminal sign-ins included, runs with
the environment its configuration sets ([environment.md](environment.md)).

## What Qwen Code advertises

- `session/load`: a session Qwen Code has is reopened with its history.
  Qwen Code also advertises `session/resume`; as it loads sessions, a v2
  client's `session/resume` goes through `session/load`.
- `session/list`: Qwen Code's sessions, as it lists them.
- Images and embedded context in prompts, so a prompt's link to an image
  file reaches Qwen Code as the image ([acp.md](acp.md)).

Qwen Code does not advertise `logout`, so acp-adapter does not either.

## What acp-adapter fills in

What the shared session gives every agent and Qwen Code's ACP does not
carry:

- Prompts held while a turn runs, steering, and permission requests that
  always close.
- A message id on every chunk of text and thought.
- A title from the first prompt until Qwen Code titles the session itself.
- Qwen Code's terminal sign-in offered to the client, below.

## Signing in

- Not signed in, Qwen Code refuses `session/new` with `auth_required`
  (`-32000`), which reaches the client as it is, Qwen Code's own sign-in
  methods in it.
- Qwen Code advertises one sign-in, "Use OpenAI API key", as a terminal
  method with its type under `_meta`. It is not offered through
  `authenticate`. To a client that advertises
  `clientCapabilities.auth.terminal`, acp-adapter offers it as its own
  login method with the argument `--login=openai`;
  `acp-adapter qwen --login=openai` runs `qwen --auth-type=openai` in the
  terminal.

## Not supported

As for every agent that speaks ACP ([acp.md](acp.md)), and:

- Qwen Code's sign-in through `authenticate`, which it advertises only as a
  terminal method.
- Qwen Code's own notifications outside ACP (`qwen/notify/…`).
