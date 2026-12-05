# The `acp-adapter` program

`acp-adapter` speaks ACP v1 as an Agent on its stdin and stdout. A client
starts it as it starts any ACP agent.

## Commands

- `acp-adapter claude [--model <model>] [--resume <session>]
  [--permission-mode <mode>] [--claude <program>] [-- <claude args>…]`
  serves Claude Code. `--resume` makes the first new session continue that
  Claude Code conversation. Arguments after `--` go to Claude Code.
- `acp-adapter --wrap -- <command>…` runs an agent that already speaks ACP
  and passes its ACP through unchanged.

Diagnostics go to stderr; `RUST_LOG` sets how much.

## Not compatible with the Go `acp-adapter`

The Go program of the same name takes other arguments. Both install a
binary named `acp-adapter`; only one can be first on `PATH`.
