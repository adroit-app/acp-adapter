#!/usr/bin/env bash
# Builds the `acp-adapter` program for release and puts it, with LICENSE and
# README.md, in the archive a GitHub release attaches:
# <dir>/acp-adapter-v<version>-<target>.tar.gz, or .zip for Windows.
#
#   archive.sh <version> [<target>] [<dir>]
#
# The target defaults to the host's, the directory to dist. The release runs
# it after stamping the version, with rustup rather than Nix, so the binary
# never refers into /nix/store; `just archive` runs it the same way. With
# CARGO_BUILD=zigbuild, in the Nix cross shell, it builds for macOS on Linux
# and checks the program (check-darwin-program.pl) before archiving it.
set -euo pipefail

version="${1:?usage: archive.sh <version> [<target>] [<dir>]}"
target="${2:-}"
dir="${3:-dist}"
if [ -z "$target" ]; then
  target="$(rustc -vV | perl -ne 'print $1 if /^host: (\S+)/')"
fi

cargo "${CARGO_BUILD:-build}" --release --locked --target "$target" -p acp-adapter-cli
if [ "${CARGO_BUILD:-build}" = zigbuild ]; then
  perl "$(dirname "$0")/check-darwin-program.pl" "target/$target/release/acp-adapter"
fi

name="acp-adapter-v${version}-${target}"
mkdir -p "$dir"
case "$target" in
*-windows-*)
  rm -f "$dir/$name.zip"
  7z a -tzip "$dir/$name.zip" "./target/$target/release/acp-adapter.exe" LICENSE README.md
  ;;
*)
  tar -czf "$dir/$name.tar.gz" -C "target/$target/release" acp-adapter -C "$PWD" LICENSE README.md
  ;;
esac
