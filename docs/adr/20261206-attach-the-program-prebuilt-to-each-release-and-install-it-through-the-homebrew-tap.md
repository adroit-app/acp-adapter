# Attach the program prebuilt to each release, and install it through the Homebrew tap

Status: Accepted

## Context

The program was installed only from the flake or built from source with
Cargo. Both need a toolchain the user may not have: Nix, or Rust. Adroit's
other programs are installed through the Homebrew tap adroit-app/homebrew-tap,
which a release updates by dispatching to it.

## Decision

A published GitHub release attaches the program, built for each supported
target, with a checksum per archive, and moves the formula
`acp-adapter` in adroit-app/homebrew-tap to the archives it attached. The
formula installs the prebuilt binary; it does not build from source.

## Alternatives considered

- A formula that builds from the tagged source. Every install would compile
  the program and its dependencies, and need Rust.
- Publish the program to crates.io for `cargo install`. Still needs Rust, and
  trusted publishing cannot create the crate (see
  20261206-publish-only-the-library-to-crates-io-from-a-github-release.md).

## Consequences

- A release's assets arrive minutes after the release itself.
- The binaries are unsigned beyond the linker's ad hoc signature; Homebrew
  installs a formula's binary without quarantine.
- Releasing needs the organization's token for dispatching to the tap.
