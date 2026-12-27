# An agent's environment

Which account and settings an agent runs with is often chosen by its
environment. A program embedding acp-adapter can run each agent it sets up
with an environment of its own, so that set-ups signed in to different
accounts run side by side.

## What the library takes

Every agent's configuration — `ClaudeConfig`, `CodexConfig`, `GeminiConfig`,
`GooseConfig`, `OpenCodeConfig`, `PiConfig` and `WrapConfig`, which Qwen Code
runs on — has `env`: variables set over the environment acp-adapter
inherited, in order. A variable given twice takes the later value. Names and
values are the operating system's strings, so a path need not be UTF-8.

acp-adapter sets it on every process it starts for that configuration:

- the agent for each session, and the start that reads what an agent that
  speaks ACP advertises;
- one-off requests, such as listing sessions, setting a title, a version
  check, the sign-in status and signing out;
- the terminal sign-in, through the configuration's login command
  (`ClaudeConfig::login_command`, `CodexConfig::login_command`,
  `GooseConfig::login_command`, and `wrap::login_command` for an agent that
  speaks ACP), which a program running the sign-in in a terminal runs as
  `LoginCommand::command` gives it. Antigravity's own,
  `antigravity::login_command`, is a process command to run as it is: it
  signs in with the configuration's program and arguments, which need not
  be UTF-8;
- the usage read, through the configuration's account
  (`ClaudeConfig::account`, `CodexConfig::account`), whose `env` holds it.

Where acp-adapter reads an agent's files itself — Claude Code's transcripts,
Pi's sessions — it looks where that environment says the agent keeps them.

Claude Code and Codex also offer `configured_login_command`, which preserves
their configuration's global arguments before the native login command.
Use it when those arguments select settings, an authentication helper or a
credential store. It returns an error if the arguments cannot be represented
by `LoginCommand`, rather than losing them or changing their text. The basic
`login_command` retains its existing behavior without these extra arguments.

## Which value wins

A setting the configuration has a field of its own for wins over the same
variable in its `env`, such as `ClaudeConfig::config_dir` over
`CLAUDE_CONFIG_DIR`, `CodexConfig::home` over `CODEX_HOME`,
`usage::Account::home`, or `PiConfig::session_dir` for
where Pi keeps its sessions; the `env` wins over
the environment acp-adapter inherited.

The terminal sign-in of an agent that speaks ACP also takes the variables
the agent's own method names, over the configuration's `env`.

## The program

`acp-adapter` takes the same environment as `--env NAME=VALUE`, and Codex's
home as `--codex-home`, as [cli.md](cli.md) describes.
