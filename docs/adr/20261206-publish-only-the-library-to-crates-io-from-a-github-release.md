# Publish only the library to crates.io, from a GitHub release

Status: Accepted

## Context

acp-adapter is a library that programs embed, and a program that serves it
on stdio. crates.io is published to through trusted publishing, so no
registry token is stored; trusted publishing can only publish a crate that
already exists, and only `acp-adapter` does. The program is installed from
the flake, which already builds it at the tag it was fetched at.

## Decision

A published GitHub release publishes the `acp-adapter` crate at the tag's
version, through trusted publishing. The program `acp-adapter-cli` is not
published to crates.io.

## Alternatives considered

- Publish the program too. Its name would first have to be claimed by hand
  with a token, and it would be a second way to install a program the flake
  already installs.
- Publish from a pushed tag. The release notes would be written after the
  crate is out, and a release could not be prepared as a draft.

## Consequences

- `cargo install acp-adapter-cli` installs from the repository (`--git`),
  not from crates.io.
- The manifests keep a placeholder version; the tag is the only record of
  it.
