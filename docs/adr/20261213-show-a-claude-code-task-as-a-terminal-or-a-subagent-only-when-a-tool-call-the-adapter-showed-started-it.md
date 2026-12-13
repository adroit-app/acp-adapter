# Show a Claude Code task as a terminal or a subagent only when a tool call the adapter showed started it

Status: Accepted

## Context

On v2 the adapter shows a background shell as an agent-owned terminal
(20261212-show-a-claude-code-background-shell-as-an-agent-owned-terminal.md)
and a background subagent as its child session. Both are decided by the
task's start, which names the tool call that started the task. Other tasks
are listed as the adapter's own task type, which a client cannot open.

A task's start need not name that tool call. The tool call's own result
names its task too: a Bash call's the shell it left running, an Agent
call's the subagent it launched. A subagent that Claude Code resumes keeps
its task, while the start of the new run names the call that resumed it.
Some tasks no tool call in the stream started at all, such as the agents a
workflow runs.

What a terminal shows comes from the tool call: Claude Code says a shell's
command only in the call's input, while the task frames carry a description
the model wrote. What a subagent shows reaches the stream as messages that
name the tool call that started it.

## Decision

On v2, a Claude Code task is a terminal or a subagent when the adapter
showed the tool call that started it and Claude Code ties the task to that
call, by the task's start, by the call's result, or, for a resumed
subagent, by the task it is already shown as. Every other task stays the
adapter's own task type, even one whose output and end Claude Code tells.

## Alternatives considered

- Show any shell task as a terminal, with its description in place of a
  command. A client would show a sentence as the command that ran.
- Open a child session for any subagent task. Nothing in the stream would
  reach it, and a client would show an agent that did nothing.

## Consequences

- A shell or an agent that no tool call the adapter showed started is
  listed as a task, with its description and progress, and has no output a
  client can open.
- A subagent resumed by another tool call runs again in the child session
  it had.
