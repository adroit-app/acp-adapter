# Usage limits

How much of an account's usage limits is used, for a program that shows how
much is left before an agent stops: the plan's allowance over a window and
when the window starts again, not what a session cost.

The limits belong to the account, not to a session, so acp-adapter gives
them two ways, in the one shape described in
[acp-extensions.md](acp-extensions.md#usage-limits):

- **Without a session**, the library reads them: `acp_adapter::usage::read`.
- **During a session**, the session tells them as the agent reports them, in
  `_acp-adapter/usage-limits/changed`. The agent's own reports are the
  freshest, so a client showing a running session's account takes them over
  what it last read.

## Reading them without a session

`usage::read` is given an `Account`: the agent, by the name acp-adapter runs
it under, the directory the agent keeps the login in (the one the account's
environment names, or else the agent's default, when not given), the agent's
program (its usual name on `PATH` when not given) and the environment it
runs with ([environment.md](environment.md)); `ClaudeConfig::account` and
`CodexConfig::account` give the account a configuration runs in. It asks the agent through the agent's own means, which runs no turn
and spends none of the limits, and answers one of:

- the account's usage, its `account` the directory the login is kept in;
  an account the agent puts no limits on has no limits;
- `Unsupported`, for an agent whose limits acp-adapter cannot read;
- `Failed`, with the reason, when the agent could not be run, is not signed
  in, or did not answer within `usage::READ_TIMEOUT`.

`usage::supported` says, without running anything, whether an agent's limits
can be read.

Each read runs the agent once; acp-adapter keeps nothing between reads, so
how often to read is the caller's to decide.

## Which agents

acp-adapter reads the limits only through what the agent itself tells: the
limits of Claude Code ([claude.md](claude.md#usage-limits)) and Codex
([codex.md](codex.md#usage-limits)), by the names `claude` and `codex`.

Gemini CLI, Qwen Code, OpenCode, Goose, Pi and other agents that speak ACP
tell none, so `usage::read` answers `Unsupported` for them and their
sessions send no `_acp-adapter/usage-limits/changed`.
