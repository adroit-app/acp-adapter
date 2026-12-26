#!/usr/bin/env bash
# Exercise cross-built release archives without invoking a compiler.
set -euo pipefail
root="$PWD"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
release="$tmp/project/target/aarch64-apple-darwin/release"
mkdir -p "$tmp/bin" "$release"
cat > "$tmp/bin/cargo" <<'CARGO'
#!/usr/bin/env bash
printf '%s\n' "$*" > "$CARGO_LOG"
CARGO
chmod +x "$tmp/bin/cargo"
# A Mach-O executable's header with one LC_BUILD_VERSION, for the given
# oldest macOS, and text after it.
mach_o() {
  perl -e '
    my ($major, $text) = @ARGV;
    binmode STDOUT;
    print pack("V8", 0xfeedfacf, 0x0100000c, 0, 2, 1, 24, 0, 0),
      pack("V6", 0x32, 24, 1, $major << 16, 26 << 16 | 1 << 8, 0), $text;
  ' "$1" "$2"
}
cp LICENSE README.md "$tmp/project/"
export PATH="$tmp/bin:$PATH" CARGO_LOG="$tmp/cargo.log" MACOSX_DEPLOYMENT_TARGET=11.0
cd "$tmp/project"
mach_o 11 'cross-built program' > "$release/acp-adapter"
CARGO_BUILD=zigbuild bash "$root/scripts/archive.sh" 1.2.3 aarch64-apple-darwin dist
expected='zigbuild --release --locked --target aarch64-apple-darwin -p acp-adapter-cli'
test "$(cat "$CARGO_LOG")" = "$expected"
tar -xOf dist/acp-adapter-v1.2.3-aarch64-apple-darwin.tar.gz acp-adapter | cmp - "$release/acp-adapter"
tar -tzf dist/acp-adapter-v1.2.3-aarch64-apple-darwin.tar.gz | sort > "$tmp/files"
printf 'LICENSE\nREADME.md\nacp-adapter\n' | sort | diff - "$tmp/files"
bash "$root/scripts/archive.sh" 1.2.3 aarch64-apple-darwin dist
test "$(cat "$CARGO_LOG")" = 'build --release --locked --target aarch64-apple-darwin -p acp-adapter-cli'

# A cross-built program that Macs it is meant for would not run, or that
# names the machine that built it, is not archived.
refused() {
  rm -rf dist
  if CARGO_BUILD=zigbuild bash "$root/scripts/archive.sh" 1.2.3 aarch64-apple-darwin dist 2> "$tmp/error"; then
    echo "error: archived a program that $1" >&2
    exit 1
  fi
  grep -qF "$2" "$tmp/error"
  test ! -e dist/acp-adapter-v1.2.3-aarch64-apple-darwin.tar.gz
}
mach_o 15 'cross-built program' > "$release/acp-adapter"
refused 'needs macOS 15' 'needs macOS 15.0, not 11.0'
mach_o 11 '/nix/store/abc-rust/lib.rs' > "$release/acp-adapter"
refused 'refers into the Nix store' 'refers into /nix/store/abc-rust/lib.rs'
