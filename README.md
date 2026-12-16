# acp-adapter

[![crates.io](https://img.shields.io/crates/v/acp-adapter.svg?label=acp-adapter)](https://crates.io/crates/acp-adapter)

Make coding agents speak the
[Agent Client Protocol](https://agentclientprotocol.com), with the same
capabilities whatever the agent.

acp-adapter follows the idea of the Go
[beyond5959/acp-adapter](https://github.com/beyond5959/acp-adapter) (MIT):
put an ACP Agent in front of coding agents that do not speak ACP. This is a
Rust rewrite, for three reasons:

- **It is a library too.** A Rust program — such as a Tauri app — runs the
  adapter in-process and talks ACP to it without a subprocess in between.
- **It holds the state agents lack.** Prompts sent while a turn runs are
  queued, delivered into the turn or after it as the client asks, and can
  be listed and withdrawn, a resent prompt runs once, permission requests
  always close, and a reloaded session
  replays its history — whether or not the agent can do these itself.
- **It follows current ACP**: it speaks ACP v2 first, with v1 for clients
  that only speak v1, including subagent sessions, elicitation and usage
  updates.

It is **not** command-line compatible with the Go program. Both install a
binary named `acp-adapter`.

```console
$ acp-adapter claude --model opus
$ acp-adapter codex --model gpt-5.5
$ acp-adapter pi --model anthropic/claude-sonnet-4-5
```

An ACP client — Zed, for example — starts one of those commands as its
agent and talks to the user's own signed-in Claude Code or Codex through
it.

## Install

```sh
brew install adroit-app/tap/acp-adapter   # macOS (Apple silicon), Linux
nix profile install github:adroit-app/acp-adapter
# or, from source:
cargo install --git https://github.com/adroit-app/acp-adapter acp-adapter-cli
```

Each installs the `acp-adapter` binary. Each
[release](https://github.com/adroit-app/acp-adapter/releases) also carries it
prebuilt, with a `.sha256` per archive, for Linux (x86_64, aarch64), macOS
(Apple silicon) and Windows (x86_64). The library alone is on crates.io
(`cargo add acp-adapter`); the program is not.

`acp-adapter claude` needs [Claude Code](https://docs.claude.com/en/docs/claude-code)
installed and signed in. `acp-adapter codex` needs
[Codex](https://github.com/openai/codex) 0.163.0 or newer, installed and
signed in.
`acp-adapter pi` needs [Pi](https://pi.dev) installed, with a model
provider set up. `acp-adapter opencode` needs
[OpenCode](https://opencode.ai) installed.

## Usage

```sh
acp-adapter claude [--model <model>] [--resume <session>] [--permission-mode <mode>]
acp-adapter codex [--model <model>] [--resume <thread>] [--codex-home <dir>] [-- <codex args>…]
acp-adapter antigravity [--agy <program>] [-- <agy acp args>…]
acp-adapter gemini [--gemini <program>] [-- <gemini args>…]
acp-adapter goose [-- <goose args>…]
acp-adapter opencode [--opencode <program>] [-- <opencode acp args>…]
acp-adapter qwen [--qwen <program>] [-- <qwen args>…]
acp-adapter acp -- <agent that speaks ACP> <its arguments>…   # e.g. gemini --acp
acp-adapter pi [--model <model>] [--thinking <level>] [--session-dir <dir>] [-- <pi args>…]
acp-adapter --wrap -- <agent that already speaks ACP>…
```

`acp-adapter acp` gives an agent that speaks ACP itself — Gemini CLI,
OpenCode, Goose, Qwen Code — the same queue and permission
handling as Claude Code and Codex; `--wrap` passes its ACP through
unchanged.

Every agent command takes `--env NAME=VALUE`, repeated, for variables the
agent runs with, its sign-in included, so that set-ups signed in to
different accounts can run side by side.

As a library (`cargo add acp-adapter`), the adapter is an ACP agent a
client connects to in-process. The v2 front is behind the `v2` feature,
which turns on the ACP SDK's unstable v2; without it the library serves v1
only. `session/set_title` and `session/fork` are behind the `session-title`
and `session-fork` features in the same way, a turn's token usage on the
v2 `state_update` that ends it behind `turn-usage`, and the agent's
`prompt_suggestions_update` behind `prompt-suggestions`. The SDK is pinned exactly, so
moving to a new SDK release moves
acp-adapter and the programs embedding it together.

```rust
use acp_adapter::acp::Client;
use acp_adapter::claude::{self, ClaudeConfig};

let helper = vec![std::env::current_exe()?.into(), "--serve-permission-tool".into()];
let agent = claude::adapter(ClaudeConfig::new(helper));
Client.v2().connect_with(agent, async |cx| {
    // initialize, session/new, session/prompt, …
    Ok(())
}).await?;
```

Codex is embedded the same way, and needs no helper program:

```rust
use acp_adapter::codex::{self, CodexConfig};

let agent = codex::adapter(CodexConfig::new());
```

Pi too, with `acp_adapter::pi::adapter(PiConfig::new())`.

An agent that speaks ACP is started once to read what it advertises, so its
adapter is awaited:

```rust
use acp_adapter::wrap::{self, WrapConfig};

let agent = wrap::adapter(WrapConfig::new("gemini", ["--acp"])).await?;
```

Gemini CLI has an entry of its own, which runs it in its ACP mode:

```rust
use acp_adapter::gemini::{self, GeminiConfig};

let agent = gemini::adapter(GeminiConfig::new()).await?;
```

Claude Code asks for permissions through an MCP server it starts itself:
the `helper` program, which calls `acp_adapter::claude::permission::serve`
with the address it is given last.

How much of an account's usage limits is used is read without a session,
for Claude Code and Codex, in one shape whatever the agent; during a session
it comes as the `_acp-adapter/usage-limits/changed` notification:

```rust
use acp_adapter::usage::{self, Account};

let usage = usage::read(&Account::new("claude")).await?;
for limit in usage.limits {
    println!("{}: {}% used", limit.label, limit.percent);
}
```

What a client can rely on is in [docs/spec/](docs/spec/), including the ACP
extensions acp-adapter defines.

Antigravity CLI is available with `acp-adapter antigravity`; install
[`agy`](https://antigravity.google/docs/ide/extensions/acp/) first.
Use `acp-adapter antigravity --login` to sign in from a terminal.
The library entry point is `antigravity::adapter(antigravity::config(args))`.
See [Antigravity CLI](docs/spec/antigravity.md) for its shared ACP behaviour.

## Agents

What a client gets from each agent; each heading links to the agent's spec.

| | [Claude Code](docs/spec/claude.md) | [Codex](docs/spec/codex.md) | [Pi](docs/spec/pi.md) | [Gemini CLI](docs/spec/gemini.md) | [Qwen Code](docs/spec/qwen.md) | [OpenCode](docs/spec/opencode.md) | [Goose](docs/spec/goose.md) | [Antigravity CLI](docs/spec/antigravity.md) | [Other ACP agents](docs/spec/acp.md) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| List sessions¹ | yes | yes | yes | — | yes | yes | yes | yes | if advertised |
| Load a session, replaying it | yes | yes | yes | yes | yes | yes | yes | yes | if advertised |
| Fork a session | yes | yes | yes | — | — | yes | — | yes | if advertised |
| Title from the agent | yes | yes | yes | — | yes | — | yes | if sent | if it gives one |
| Title set by the client | yes | yes | — | — | — | — | — | — | — |
| Config options | model, effort, mode | model, effort | model, thinking | — | the agent's² | model, mode | the agent's² | the agent's² | the agent's² |
| Images in prompts | yes | yes | yes | yes | yes | yes | yes | yes | if advertised |
| Sign-in³ | terminal | terminal | — | in ACP | terminal | — | terminal⁴ | the agent's | the agent's |
| Sign-out | yes | yes | — | — | — | — | — | yes | if advertised |
| Context usage | yes | yes | yes | — | if sent | yes | yes | if sent | if sent |
| Usage limits⁵ | yes | yes | — | — | — | — | — | — | — |
| Subagents⁶ | yes | yes | — | — | — | — | — | — | — |
| Elicitation forms⁷ | yes | yes | — | — | — | — | — | — | — |

1. On ACP v2, `session/list` also lists the sessions open on the connection,
   whatever the agent.
2. The options the agent opens a session with, set on the agent.
3. "terminal": offered to a client that advertises
   `clientCapabilities.auth.terminal`, which reruns the adapter with the
   method's arguments in a terminal. "in ACP": the agent's own methods,
   through `authenticate` (`auth/login` on v2). "the agent's": both, as the
   agent advertises them.
4. Goose has no account; its method runs `goose configure` to set up a
   provider.
5. Read without a session with `usage::read`, and told during one as
   `_acp-adapter/usage-limits/changed` ([usage-limits.md](docs/spec/usage-limits.md)).
6. A subagent's work in a child session of its own, for a client that
   advertises `subagents`; otherwise its tool calls show on the session.
7. A question with options as an `elicitation/create` form, for a client that
   advertises form elicitation; otherwise as a permission request with one
   option per answer.

Whatever the agent, the adapter queues prompts sent during a turn, which the
client can list, withdraw and deliver into the turn where the agent takes
them, runs a resent prompt once, closes every permission request, titles a session from its first
prompt until the agent titles it, and runs the agent with the environment
it is given (`--env`, or `env` in the library's configuration).

## Development

Enter the development shell with `nix develop` (or copy `.envrc.sample` to
`.envrc` and `direnv allow`), then:

```sh
just fmt        # format every source
just ci         # everything CI runs: format check, lint, tests, the stamp and the package
just archive    # the release archive of the program for this host, into dist/
just workflows  # lint and audit the workflow files, as CI does
```

`nix develop .#agents` adds the agents acp-adapter runs (Claude Code, Codex,
Gemini CLI, OpenCode, Goose, Qwen Code and Pi), at the versions nixpkgs
carries, to record a replay fixture or try a backend by hand. Each still
needs your own sign-in; CI never runs them.

### CI platforms

Routine CI runs on Linux. It also compiles and links Darwin Rust binaries
and tests on Linux with `nix develop .#cross -c just darwin`; this does not
run the resulting programs. The cross shell pins Zig through nixpkgs and a
checksum-verified macOS SDK, with macOS 11 as the deployment target.

Use the **Native verification** workflow on the intended branch to run the
macOS tests and archive. There is no scheduled native build. Run it before releasing
changes that need native execution coverage; a Linux cross-build cannot
verify AppKit, system integration or runtime behavior.

Release Darwin CLI archives are cross-built on Linux. Darwin Nix packages
are still built, cached and pinned on macOS for releases. Their build can
also be requested through the native workflow; routine Nix builds cover
both Linux architectures.

Windows runtime tests and archive checks are available through the manually dispatched
**Native Windows verification** workflow. Routine CI does not acquire a
Windows runner; release Windows artifacts remain supported.

### Releasing

Write the notes and publish a GitHub release with a new tag `vX.Y.Z` on
main. The release workflow stamps that version over the manifests' `0.0.0`,
publishes the `acp-adapter` crate to crates.io through trusted publishing (no
token is stored), builds the flake from the tag so
`nix profile install github:adroit-app/acp-adapter/vX.Y.Z` reports the
release, attaches the program's archives and their checksums to the release,
and dispatches to [adroit-app/homebrew-tap](https://github.com/adroit-app/homebrew-tap),
which moves `Formula/acp-adapter.rb` to them. Nothing is committed for a
release: the tag is the only record of the version.

Dependabot keeps the crates and the actions current, except
`agent-client-protocol`, which moves by hand; a weekly workflow does the same
for `flake.lock`.

The design lives in [docs/concept.md](docs/concept.md), the decisions behind it
in [docs/adr/](docs/adr/), and the behaviour it promises in
[docs/spec/](docs/spec/).

## License

MIT. See [LICENSE](LICENSE).
