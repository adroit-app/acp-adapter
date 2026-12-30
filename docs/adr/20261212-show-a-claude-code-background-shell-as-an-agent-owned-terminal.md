# Show a Claude Code background shell as an agent-owned terminal

Status: Accepted. Its statement that Codex's background commands are not
shown is superseded by
20261230-list-a-command-codex-left-running-as-the-tool-call-that-started-it.md

## Context

Claude Code can run a shell command in the background. The tool call that
starts it ends at once, the command runs on, its output goes to a file, and
Claude Code says when it ended: how, and after how long, but not its exit
code. The adapter lists such a shell among a session's background work as a
task of the adapter's own type, which no other client knows to show as a
running command, which has no output, and which is not tied to the tool
call that started it.

ACP v2 lets an agent own terminals: it tells a terminal's command, output
and exit itself, a tool call's content can point to the terminal, and the
background work of a session can list it.

## Decision

On v2, a background shell Claude Code runs is a terminal the agent owns. It
is told when the shell starts, the tool call that started it points to it,
and the session's background work lists it while it runs. When Claude Code
says the shell ended, the terminal exits with an exit status that has no
exit code, and how it ended and how long it ran go in its
`_meta.acpAdapter`. The shell's output is read from the file Claude Code
writes, by the process that runs Claude Code rather than by the translation,
and is told once, when the shell ends.

The adapter's own task type stays for background work that has no
counterpart in ACP. Codex's background commands are not shown: its protocol
can neither list them nor say when one ends.

## Alternatives considered

- Keep listing the shell as a task of the adapter's own type. Clients would
  need this adapter's extension to show what ACP already has an item for,
  and still get no output.
- Show the shell as the tool call that started it, left in progress. Claude
  Code reports that tool call finished and goes on with its turn; the
  adapter would contradict the agent, and a turn would end with a tool call
  still running.

## Consequences

- A client shows a background shell as it shows any terminal, beside the
  tool call that started it, without knowing this adapter.
- The output appears only when the shell ends; while it runs, a client sees
  the command and no output.
- A missing exit code is not success: how the shell ended is in its
  `_meta.acpAdapter`.
- The terminal is told on the path of
  20261212-let-translations-tell-what-only-acp-v2-can-carry.md, so v1
  clients see only the tool call that started the shell.
- A Codex session lists no background commands, so a host cannot keep one
  alive for their sake.
