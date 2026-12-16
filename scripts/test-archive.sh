#!/usr/bin/env bash
# Exercise cross-built release archives without invoking a compiler.
set -euo pipefail
root="$PWD"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/project/target/aarch64-apple-darwin/release"
cat > "$tmp/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$CARGO_LOG"
CARGO
chmod +x "$tmp/bin/cargo"
printf 'cross-built program\n' > "$tmp/project/target/aarch64-apple-darwin/release/acp-adapter"
cp LICENSE README.md "$tmp/project/"
export PATH="$tmp/bin:$PATH" CARGO_LOG="$tmp/cargo.log"
cd "$tmp/project"
CARGO_BUILD=zigbuild bash "$root/scripts/archive.sh" 1.2.3 aarch64-apple-darwin dist
expected='zigbuild --release --locked --target aarch64-apple-darwin -p acp-adapter-cli'
test "$(cat "$CARGO_LOG")" = "$expected"
test "$(tar -xOf dist/acp-adapter-v1.2.3-aarch64-apple-darwin.tar.gz acp-adapter)" = 'cross-built program'
tar -tzf dist/acp-adapter-v1.2.3-aarch64-apple-darwin.tar.gz | sort > "$tmp/files"
printf 'LICENSE\nREADME.md\nacp-adapter\n' | sort | diff - "$tmp/files"
bash "$root/scripts/archive.sh" 1.2.3 aarch64-apple-darwin dist
test "$(cat "$CARGO_LOG")" = 'build --release --locked --target aarch64-apple-darwin -p acp-adapter-cli'
