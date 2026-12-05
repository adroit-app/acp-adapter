# Concept

This document describes what acp-adapter is for and the ideas every design
decision rests on. It is rewritten in place as the concept evolves; decisions
built on it are recorded as ADRs.

## What it is

An ACP Agent in front of coding agents that do not speak the Agent Client
Protocol. It drives the agent through the interface the agent already has —
Claude Code's `stream-json` mode, for example — translates what the agent
says into ACP, and keeps whatever state the agent does not keep itself: the
prompts waiting for the agent, the permission requests still open, the
history a reloaded session replays. A client talks to every agent the same
way and gets the same capabilities from each.

It is a program (`acp-adapter`, speaking ACP on stdio) and a Rust library
that runs the same adapter inside another program.

## Who it is for

- Authors of ACP clients — editors, chat windows, orchestrators — who want
  more agents than the ones that speak ACP natively.
- Rust applications that want to host an agent in-process and talk to it in
  ACP, without a subprocess speaking ACP in between.
- People who already use a coding agent with their own sign-in and want to
  use it from an ACP client as it is.

## Principles

- **The agent's own interface, as a user would use it.** The adapter starts
  the agent's own program, signed in the way the user signed it in. It does
  not reimplement the agent or go around its terms of use.
- **Same capabilities from every agent.** What one agent lacks, the adapter
  holds: a client never has to know which agent is behind it to queue a
  prompt, answer a permission request or reload a session.
- **Translation is pure.** Each agent's translation is a function from the
  agent's messages to ACP messages, with no IO, so recorded sessions replay
  in tests exactly.
- **Current ACP.** The adapter follows the protocol as it is now, including
  its newest stable additions, and takes the next version as it settles.

## What it does not do

- It is not an ACP client, and it does not talk to models directly.
- It does not store its own copy of a conversation; history comes from the
  agent's own records.
- It is not command-line compatible with the Go `acp-adapter` it follows.
