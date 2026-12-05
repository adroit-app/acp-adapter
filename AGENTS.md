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
- **Translation is pure.** An agent's translation takes the agent's messages
  and gives ACP updates and the messages to send the agent, with no IO. Tests
  replay recorded agent output through it; they never start a real agent.
- **No ports in tests.** Tests talk over pipes and Unix sockets they own. A
  test that has to open a network port runs in a disposable VM, not on the
  host.
- **ACP comes from the official SDK.** Use `agent-client-protocol` and its
  `v1::schema` types; never copy the protocol's types here.

## Quality gate

Run `just ci` before reporting a change as done. CI runs the same recipe.

## Layout

| Path | What lives there |
| --- | --- |
| `crates/core/` | the ACP Agent side every agent shares: sessions, the prompt queue, permissions, deduplication |
| `crates/claude/` | Claude Code: the translation of its stream-json, its transcripts, its permission prompt tool and its process |
| `crates/wrap/` | agents that already speak ACP, passed through |
| `crates/acp-adapter/` | the `acp-adapter` program |
| `docs/` | concept, ADRs, specs |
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
| `core` | `crates/core/` |
| `claude` | `crates/claude/` |
| `wrap` | `crates/wrap/` |
| `app` | `crates/acp-adapter/` |
| `docs` | `docs/concept.md`, `README.md`, `AGENTS.md`, `LICENSE` |
| `adr` | `docs/adr/` |
| `spec` | `docs/spec/` |
| `ci` | `.github/` |
| `nix` | `flake.nix`, `flake.lock` |
| `tooling` | `justfile`, `rust-toolchain.toml`, `Cargo.toml`, `.envrc.sample`, `.gitignore`, `.gitattributes`, `VERSION`, `scripts/` |
| `deps` | dependency updates |

Add a row when a new area appears.
