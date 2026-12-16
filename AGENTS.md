# acp-adapter

Make coding agents speak the Agent Client Protocol, with the same capabilities
whatever the agent.

## How it is built

- **Test first.** Red → green → refactor. Write the failing test before the
  code that makes it pass.
- **Each layer holds one thing.** Put a fact in the one layer that owns it,
  and nowhere else.

  | Layer | Holds |
  | --- | --- |
  | `docs/concept.md` | what this is and for whom |
  | `docs/adr/` | one decision and why it was made |
  | `docs/spec/` | the behaviour users and other components can rely on |
  | Tests | the details that pin the behaviour down: rules, boundaries, tables |
  | Code | how it is done |
  | Commits | why a change was made |
  | Comments | why it is not done another way |

  Before writing, fixing or reviewing a record, read `docs/adr/README.md`;
  before writing, fixing or reviewing a spec, read `docs/spec/README.md`.
  Follow their writing order.
- **Dependencies are current.** Before adding or bumping one, look up its
  latest release in the registry. Do not copy a version from memory or from
  another repository.
  The ACP SDK is the exception: it is pinned exactly, and moving it moves
  acp-adapter, the programs embedding it and the hosts serving it together
  (see the ADR on speaking ACP v2 first).
- **Translation is pure.** An agent's translation takes the agent's messages
  and gives ACP updates and the messages to send the agent, with no IO. Tests
  replay recorded agent output through it; they never start a real agent.
- **No ports in tests.** Tests talk over pipes and Unix sockets they own. A
  test that has to open a network port runs in a disposable VM, not on the
  host.
- **ACP comes from the official SDK.** Use `agent-client-protocol` and its
  `v1::schema` types; never copy the protocol's types here.

## Quality gate

Run `just ci` before reporting a change as done. Routine CI runs the same recipe on Linux and Windows.
Darwin compilation runs on Linux with `nix develop .#cross -c just darwin`;
macOS execution checks are requested through the Native verification workflow.

## Layout

| Path | What lives there |
| --- | --- |
| `crates/acp-adapter/` | the library: the ACP Agent side every agent shares (`adapter`), each agent's translation and process (`claude`, `codex`, `pi`, …); everything a program embedding the adapter needs, and nothing of a command line |
| `crates/acp-adapter-cli/` | the program, whose binary is `acp-adapter`: arguments, stdio, the permission tool's entry point |
| `docs/` | concept, ADRs, specs, and references on the agents driven |
| `scripts/` | the release's version stamp |

## Language

- README, docs and commit messages: English
- Code comments, log and error messages: English

## Commits

Scoped Commits:

```
<scope>: <description>

<why this change is needed>
```

- The scope names where the change is, from the table below. Several scopes
  are joined with `, `; a change across the whole tree uses `treewide`.
- The description starts in lower case, has no trailing period, and stays
  within 72 characters.
- The body explains why. The code shows how; the tests show what.
- A release commit is `release: vX.Y.Z`.
- A breaking change says so in the body and carries a `BREAKING CHANGE:`
  trailer.

| Scope | Covers |
| --- | --- |
| `adapter` | `crates/acp-adapter/src/adapter/`, the shared ACP Agent side |
| `claude` | `crates/acp-adapter/src/claude/`, Claude Code |
| `codex` | `crates/acp-adapter/src/codex/`, Codex |
| `antigravity` | `crates/acp-adapter/src/antigravity.rs`, Antigravity CLI |
| `gemini` | `crates/acp-adapter/src/gemini.rs`, Gemini CLI |
| `goose` | `crates/acp-adapter/src/goose/`, Goose |
| `pi` | `crates/acp-adapter/src/pi/`, Pi |
| `wrap` | `crates/acp-adapter/src/wrap/`, agents that already speak ACP |
| `opencode` | `crates/acp-adapter/src/opencode.rs`, OpenCode |
| `qwen` | `crates/acp-adapter/src/qwen.rs`, Qwen Code |
| `lib` | the rest of `crates/acp-adapter/` |
| `cli` | `crates/acp-adapter-cli/` |
| `docs` | `docs/concept.md`, `README.md`, `AGENTS.md`, `LICENSE` |
| `adr` | `docs/adr/` |
| `spec` | `docs/spec/` |
| `ci` | `.github/` |
| `nix` | `flake.nix`, `flake.lock` |
| `tooling` | `justfile`, `rust-toolchain.toml`, `Cargo.toml`, `.envrc.sample`, `.gitignore`, `.gitattributes`, `VERSION`, `scripts/` |
| `deps` | dependency updates |

Add a row when a new area appears.
