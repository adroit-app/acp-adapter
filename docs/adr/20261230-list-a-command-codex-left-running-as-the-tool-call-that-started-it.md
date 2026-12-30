# List a command Codex left running as the tool call that started it

Status: Accepted. Supersedes the statement that Codex's background commands
are not shown in
20261212-show-a-claude-code-background-shell-as-an-agent-owned-terminal.md.

## Context

Codex can end a turn while a command it started runs on. Its background
commands were not shown because its protocol was thought neither to list them
nor to say when one ends. It does both: an experimental request lists the
commands a thread left running, and the item each one started as completes
when it ends. Without the list, a host cannot tell an idle Codex session from
one at work, and must keep both alive.

Unlike Claude Code, Codex does not report the tool call finished when the
command goes to the background: the call stays in progress, its output keeps
coming, and it ends with the command's own result.

## Decision

On v2, the session's background work lists a command Codex left running as
the tool call that started it. Codex's own list decides what runs; without
it, the session tells no list rather than one put together from the events
seen.

## Alternatives considered

- Show the command as an agent-owned terminal, as a Claude Code background
  shell is. The tool call already shows the command, its output and its end;
  a terminal would show the same command twice.
- List it as work of the adapter's own type. Clients would need this
  adapter's extension to find the tool call that ACP has an item for.
- Take a command that started and has not ended as running, without asking
  Codex. An older or newer Codex that leaves out an event would then have a
  session called empty, or busy, for good.

## Consequences

- A turn can end with a tool call still in progress.
- A host can stop or move a Codex session once its list is empty.
- The list rests on a request Codex calls experimental. A Codex that drops it
  goes back to telling no list.
