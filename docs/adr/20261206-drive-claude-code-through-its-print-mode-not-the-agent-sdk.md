# Drive Claude Code through its print mode, not the Agent SDK

Status: Accepted

## Context

An adapter for Claude Code can either embed the Claude Agent SDK or start the
user's own `claude` program. Anthropic asks those who build products on the
Agent SDK to authenticate with API keys. acp-adapter is for people who use
Claude Code with their own sign-in and want to use it from an ACP client; for
them the program they installed, used as documented, is ordinary use.

## Decision

The adapter starts the user's `claude` in print mode with stream-json on
stdin and stdout, and translates that stream. It does not use the Agent SDK.

## Alternatives considered

- The Claude Agent SDK, as the official ACP adapter does. It would require an
  API key from users who already have a signed-in Claude Code, and it is a
  TypeScript library, which a Rust crate can only reach through another
  process anyway.
- Claude Code's interactive terminal interface, driven through a pseudo
  terminal. Its output is meant for people, not programs, and changes with
  every release.

## Consequences

- Only what print mode exposes can be translated. What it lacks — a queue of
  prompts that can be listed and removed, an interrupt that keeps the
  process, history replay — the adapter provides itself.
- The adapter depends on the stream-json format, which Claude Code does not
  version. Translation is pure and tested against recorded streams, so a
  changed format shows up as a failing replay.
