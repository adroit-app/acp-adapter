# What each agent tells of its account's usage limits

A survey of how each agent acp-adapter drives tells the plan's usage limits
(how much of a window's allowance is used, and when it resets), outside a
session and during one. It was made on 2026-12-07 from the agents' published
sources, without running them; the commits read are named per agent. Where
it says "not told", nothing was found in the code path acp-adapter drives.

## Claude Code

Read through Claude Code (`claude/usage.rs`).

- Outside a session: the stream-json control request `get_usage` (marked
  experimental in `@anthropic-ai/claude-agent-sdk` 0.3.337,
  `SDKControlGetUsageRequest`), with `skip_behaviors: true` to skip the scan
  of local transcripts. The answer's `rate_limits.limits[]` are the rows of
  the plan's usage endpoint (`kind`, `group`, `percent`, `severity`,
  `resets_at` as RFC 3339, `scope` naming a model or surface); older answers
  carry only the named windows `five_hour`, `seven_day`, `seven_day_opus`,
  `seven_day_sonnet` and `model_scoped` (`utilization`, `resets_at`).
  `rate_limits` is null for an API key, Bedrock or Vertex.
- During a session: `rate_limit_event` (`SDKRateLimitEvent`), sent when the
  limits change, for subscription accounts only. It tells one window
  (`rateLimitType`, `utilization` as a fraction, `resetsAt` in seconds,
  `status`), so acp-adapter answers it by asking `get_usage` for all of them.

## Codex

Read through Codex's app server (`codex/usage.rs`), from `openai/codex`
`codex-rs/app-server-protocol/src/protocol/v2/account.rs` at `4a7cc49`.

- Outside a session: `account/rateLimits/read`, answered with
  `rateLimits` (one bucket) and `rateLimitsByLimitId` (every bucket), each a
  `RateLimitSnapshot` whose `primary` and `secondary` windows carry
  `usedPercent`, `windowDurationMins` and `resetsAt` in seconds. It needs a
  ChatGPT sign-in; `account/read` tells an API-key account apart.
- During a session: `account/rateLimits/updated`, a sparse snapshot to be
  merged into the last read or read again; acp-adapter reads again.

## Gemini CLI

Not told; only Gemini CLI's own HTTP call reads it (`google-gemini/gemini-cli`
at `8ba1fdb`).

- Gemini CLI calls `POST cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`
  for "Login with Google" accounts (`packages/core/src/code_assist/server.ts`),
  answered with per-model `buckets` of `remainingAmount`,
  `remainingFraction` and `resetTime`, which `/stats` shows. No ACP method or
  command line exposes it, and API-key and Vertex sign-ins have no quota.
- During a session the ACP `session/prompt` answer's `_meta.quota` carries
  token counts only, and a quota error reaches the client as a 429 without
  its retry time.

## Qwen Code

Not told (`QwenLM/qwen-code` at `455ee24`). The free OAuth tier and its
daily request limit are gone; the subscription's account calls return no
usage. Only when the subscription quota is spent does a failed
`session/prompt` carry `data.subscriptionQuota` with the time it resets.

## OpenCode

Not told over ACP (`sst/opencode` at `f1e5f7b`). OpenCode's HTTP server has
`GET /api/experimental/usage/limits`, which covers only OpenCode's own
billing (the OpenCode Go windows and OpenCode Console budgets), and is
reached only by running OpenCode as a server on a port. For other
providers OpenCode tells limits only as errors: a failed prompt's
`errorName` (`provider.rate-limit`, `provider.go-limit`, …) and
`retryAfterMs`, and retry state under `session_info_update._meta`.

## Goose

Not told (`block/goose` at `fa09753`). Its `_goose/unstable/*` ACP methods
have none, and a rate-limited or out-of-credit turn fails without a window
or reset time, whatever the provider.

## Pi

Not told over its RPC (`badlogic/pi-mono` at `2989ae1`). `get_session_stats`
is the session's tokens and cost. A ChatGPT subscription's usage-limit error
reaches the RPC only as message text with the time to wait; the providers'
rate-limit headers reach only Pi's in-process extensions.
