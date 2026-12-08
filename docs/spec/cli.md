# The `acp-adapter` program

`acp-adapter` speaks ACP as an Agent on its stdin and stdout: v2, and v1 to
clients that ask for it (see [protocol.md](protocol.md)). A client starts it
as it starts any ACP agent.

## Commands

- `acp-adapter claude [--model <model>] [--resume <session>]
  [--permission-mode <mode>] [--claude <program>] [-- <claude args>…]`
  serves Claude Code. `--resume` makes the first new session continue that
  Claude Code conversation. Arguments after `--` go to Claude Code.
- `acp-adapter claude --login [--console]` signs Claude Code in
  (`claude auth login`) in the terminal it runs in and exits as the login
  did, with `--console` for an Anthropic Console account. These are the
  arguments of the login methods `acp-adapter claude` offers clients; a
  client appends them to the command it starts the adapter with, and they
  sign in even when that command ends in `-- <claude args>…`.
- `acp-adapter codex [--model <model>] [--resume <thread>] [--codex <program>]
  [--codex-home <dir>] [-- <codex args>…]` serves Codex through its app
  server. `--resume` makes the first new session continue that Codex thread.
  `--codex-home` is the directory Codex keeps its login, configuration and
  threads in (`CODEX_HOME`), over one `--env` names; its sign-in and its
  sessions both use it. Arguments after `--` go to Codex before
  `app-server`, such as `-c key=value`.
- `acp-adapter codex --login [--device-auth]` signs Codex in (`codex
  login`) in the terminal it runs in and exits as the login did, with
  `--device-auth` to sign in by a code entered on another device. These are
  the arguments of the login methods `acp-adapter codex` offers clients,
  and sign in even when appended after `-- <codex args>…`.
- `acp-adapter gemini [--gemini <program>] [-- <gemini args>…]` serves
  Gemini CLI, run in its ACP mode, as [gemini.md](gemini.md) describes.
  Arguments after `--` go to Gemini CLI, such as `--model <model>`.
- `acp-adapter goose [--goose <program>] [-- <goose args>…]` serves Goose
  through `goose acp`, as [goose.md](goose.md) describes. Arguments after
  `--` go to Goose after `acp`.
- `acp-adapter goose --login` sets Goose up (`goose configure`) in the
  terminal it runs in and exits as the configuration did. These are the
  arguments of the login method `acp-adapter goose` offers clients, and
  set Goose up even when appended after `-- <goose args>…`.
- `acp-adapter opencode [--opencode <program>] [-- <opencode acp args>…]`
  serves OpenCode through `opencode acp`, as [opencode.md](opencode.md)
  describes. Arguments after `--` go to `opencode acp`.
- `acp-adapter acp -- <command> <args>…` runs an agent that speaks ACP
  itself behind the adapter, as [acp.md](acp.md) describes, such as
  `acp-adapter acp -- gemini --acp`.
- `acp-adapter acp --login=<method> -- <command> <args>…` runs the
  agent's own terminal sign-in `<method>` in the terminal it runs in and
  exits as the sign-in did. These are the arguments of the agent's login
  methods `acp-adapter acp` offers clients, and sign in even when
  appended after the agent's command.
- `acp-adapter pi [--model <model>] [--thinking <level>]
  [--session-dir <dir>] [--pi <program>] [-- <pi args>…]` serves Pi through
  its RPC mode. `--model` and `--thinking` are the model and thinking level
  Pi starts with, as Pi takes them; `--session-dir` is where Pi keeps its
  sessions. Arguments after `--` go to Pi.
- `acp-adapter qwen [--qwen <program>] [-- <qwen args>…]` serves Qwen Code
  in its ACP mode, as [qwen.md](qwen.md) describes. Arguments after `--`
  go to Qwen Code, after `--acp`.
- `acp-adapter qwen --login=<method>` runs Qwen Code's own terminal
  sign-in `<method>`, as `acp-adapter acp --login` does.
- `acp-adapter antigravity [--agy <program>] [-- <agy acp args>…]`
  serves Antigravity CLI through its official ACP server, as
  [antigravity.md](antigravity.md) describes.
- `acp-adapter antigravity --login` signs in through Antigravity's terminal
  flow and exits. Extra agent arguments and `--env` apply to sign-in too.
- `acp-adapter --wrap -- <command>…` runs an agent that already speaks ACP
  and passes its ACP through unchanged.

Every agent command but `--wrap` takes `--env NAME=VALUE`, repeated for
more: a variable every process the adapter starts for the agent runs with,
its sign-in included, over the environment the adapter inherited, a later
one of the same name winning ([environment.md](environment.md)). The name
runs to the first `=`. A client signing in appends the login arguments to
the same command, so the sign-in runs with the same variables as the
sessions.

Diagnostics go to stderr; `RUST_LOG` sets how much.

## Not compatible with the Go `acp-adapter`

The Go program of the same name takes other arguments. Both install a
binary named `acp-adapter`; only one can be first on `PATH`.
