# Answer Claude Code's permission prompts through an MCP tool the adapter serves

Status: Accepted

## Context

In print mode Claude Code cannot ask the user whether a tool may run. Its
documented way to delegate the question is `--permission-prompt-tool`, which
names an MCP tool that Claude Code calls with the tool and its input and that
answers allow or deny. An ACP client expects the same question as
`session/request_permission`.

## Decision

The adapter serves that MCP tool itself. Claude Code starts it as an MCP
server over stdio; the server relays each call to the adapter over a local
socket the adapter owns, and the adapter turns it into an ACP permission
request and relays the answer back.

## Alternatives considered

- The undocumented control messages the Agent SDK exchanges with Claude Code
  on stdin and stdout. They are not a public interface and change without
  notice.
- An MCP server over HTTP inside the adapter. It needs a network port, which
  other users on the machine can reach, where a socket in a private
  directory cannot be reached.
- Running Claude Code with permissions bypassed. The user would lose the say
  over what the agent does.

## Consequences

- The relay is a second entry point of the adapter's own program, so an
  application embedding the library names a program that serves it.
- Every permission request is a call that waits on the adapter; a request the
  client never answers keeps Claude Code waiting, so the adapter answers
  every open request when the turn is cancelled.
