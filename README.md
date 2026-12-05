# acp-adapter

Make coding agents speak the Agent Client Protocol, with the same
capabilities whatever the agent.

acp-adapter follows the idea of the Go
[beyond5959/acp-adapter](https://github.com/beyond5959/acp-adapter) (MIT):
put an ACP Agent in front of coding agents that do not speak ACP. This is a
Rust rewrite, for three reasons:

- **It is a library too.** A Rust program — such as a Tauri app — runs the
  adapter in-process and talks ACP to it without a subprocess in between.
- **It holds the state agents lack.** Prompts sent while a turn runs are
  queued and can be listed and withdrawn, a resent prompt runs once, a turn
  can be steered, permission requests always close, and a reloaded session
  replays its history — whether or not the agent can do these itself.
- **It follows current ACP**, including subagent sessions, elicitation and
  usage updates, and takes ACP v2 as it settles.

It is **not** command-line compatible with the Go program. Both install a
binary named `acp-adapter`.

```console
$ acp-adapter claude --model opus
```

An ACP client — Zed, for example — starts that command as its agent and
talks to the user's own signed-in Claude Code through it.

## Install

```sh
cargo install acp-adapter-cli   # installs the `acp-adapter` binary
nix profile install github:adroit-app/acp-adapter
```

`acp-adapter claude` needs [Claude Code](https://docs.claude.com/en/docs/claude-code)
installed and signed in.

## Usage

```sh
acp-adapter claude [--model <model>] [--resume <session>] [--permission-mode <mode>]
acp-adapter --wrap -- <agent that already speaks ACP>…
```

As a library (`cargo add acp-adapter`), the adapter is an ACP agent a
client connects to in-process:

```rust
use acp_adapter::acp::Client;
use acp_adapter::claude::{self, ClaudeConfig};

let helper = vec![std::env::current_exe()?.into(), "--serve-permission-tool".into()];
let agent = claude::adapter(ClaudeConfig::new(helper));
Client.v1().connect_with(agent, async |cx| {
    // initialize, session/new, session/prompt, …
    Ok(())
}).await?;
```

Claude Code asks for permissions through an MCP server it starts itself:
the `helper` program, which calls `acp_adapter::claude::permission::serve`
with the address it is given last.

What a client can rely on is in [docs/spec/](docs/spec/), including the ACP
extensions acp-adapter defines.

## Development

Enter the development shell with `nix develop` (or copy `.envrc.sample` to
`.envrc` and `direnv allow`), then:

```sh
just fmt   # format every source
just ci    # everything CI runs: format check, lint, tests
```

The design lives in [docs/concept.md](docs/concept.md), the decisions behind it
in [docs/adr/](docs/adr/), and the behaviour it promises in
[docs/spec/](docs/spec/).

## License

MIT. See [LICENSE](LICENSE).
