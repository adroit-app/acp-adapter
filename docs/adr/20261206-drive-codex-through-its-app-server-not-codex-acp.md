# Drive Codex through its app server, not codex-acp

Status: Accepted

## Context

Codex offers programs `codex app-server`: JSON-RPC over stdio that starts
and resumes threads, runs turns, streams their items, and asks for
approvals. `codex-acp` already puts an ACP agent in front of that server.
It keeps its own queue of prompts, recognises resent prompts itself, and
steers by injecting into the running turn, none of which acp-adapter's
shared layer can see. Wrapped behind acp-adapter, a prompt would be queued
twice and steering would mean two different things.

## Decision

acp-adapter starts the user's `codex app-server` itself and translates its
protocol, as it translates Claude Code's stream. The shared layer alone
queues, deduplicates and steers.

## Alternatives considered

- Wrap `codex-acp` with `--wrap`. Its queue, keys and steering would stand
  beside the shared layer's, and a client could not tell which it got.
- Drive Codex's terminal interface through a pseudo terminal. Its output is
  meant for people and changes with every release.
- `codex exec --json`. It runs one prompt per process and asks no
  approvals, so neither a running turn's questions nor an interrupt that
  keeps the thread could be served.

## Consequences

- The adapter depends on the app-server protocol, which Codex versions only
  by its own release. The translation is pure and tested against
  transcripts in the shapes of the generated schema, and a Codex older than
  the oldest schema compared is refused at once.
- What codex-acp adds beyond the app server — its own command handling,
  rate-limit notices, plan mode — is not inherited and has to be added here
  where it is wanted.
