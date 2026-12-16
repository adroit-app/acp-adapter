# Run `nix develop` (or use direnv) first so every tool is on PATH.

set shell := ["bash", "-euo", "pipefail", "-c"]

# List the recipes.
default:
    @just --list

# Format every source.
fmt:
    cargo fmt --all
    nix fmt flake.nix

# Check formatting without changing files.
fmt-check:
    cargo fmt --all --check

# Lint with every warning as an error.
lint:
    cargo clippy --workspace --all-targets -- -D warnings
    # The library alone, without the v2 front the program turns on.
    cargo clippy -p acp-adapter --all-targets -- -D warnings

# Run the tests.
test:
    cargo test --workspace
    # The library alone, without the v2 front the program turns on.
    cargo test -p acp-adapter

# Stamp a copy of the manifests the way a release does, so a placeholder the
# release workflow would no longer find fails here, on every OS.
stamp-check:
    tmp=$(mktemp -d) && cp Cargo.toml Cargo.lock "$tmp" && perl scripts/stamp-version.pl 0.0.0-ci "$tmp"

# The library packaged and built from its package alone, as `cargo publish`
# verifies it on release: a file the build reads that the package leaves out
# fails here, not after a release is out. `--allow-dirty` because under jj the
# working copy is always ahead of git's HEAD.
package:
    cargo package -p acp-adapter --allow-dirty

# The program in the archive a release attaches, for this host, into dist/.
# A release build: CI runs it so the archiving is not first tried on a
# release. A release stamps the version first and builds outside Nix.
archive version="0.0.0-ci":
    scripts/archive.sh {{ version }}

# Workflow files: syntax and expression errors, then security smells. CI runs
# the same two in its own job, since Windows has neither.
workflows:
    actionlint
    zizmor --min-severity low --config .github/zizmor.yml .

# Everything CI runs.
ci: fmt-check lint test stamp-check package archive-check

# Compare the installed CLI's native messages and fields with the reviewed
# inventory. No account, agent turn or network port is needed.
codex-schema-check program="codex":
    tmp=$(mktemp -d) && trap 'rm -rf "$tmp"' EXIT && {{ program }} app-server generate-json-schema --experimental --out "$tmp" && CODEX_SCHEMA_DIR="$tmp" cargo test -p acp-adapter --test codex_schema -- --include-ignored

# Verify both native and cross-built release archives without a compiler.
archive-check:
    bash scripts/test-archive.sh

# Compile and link Darwin binaries and tests; run them on macOS separately.
darwin:
    cargo zigbuild --locked --workspace --all-targets --target aarch64-apple-darwin
    cargo zigbuild --locked -p acp-adapter --all-targets --target aarch64-apple-darwin
