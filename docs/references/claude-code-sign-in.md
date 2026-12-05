# How a signed-out Claude Code looks

What `crates/acp-adapter/src/claude/auth.rs` matches, where each shape came
from, and how to check it. None of these were captured from Claude Code by
this project yet; the way to capture them without touching anyone's login
is below. They come
from the official Claude Code ACP adapter
([zed-industries/claude-code-acp](https://github.com/zed-industries/claude-code-acp),
commit `2c2c600`): its `auth-status.ts`, `result-end.ts`, `message-filters.ts` and their
tests.

## Assumed shapes

- `claude auth status --json` prints an object with `loggedIn` (boolean),
  `authMethod`, `apiProvider` (`firstParty`, `bedrock`, `vertex`, …),
  `apiKeySource`, `email`, `orgName`, `subscriptionType`. A signed-out Claude
  Code exits 1 and still prints it.
- A turn that cannot reach the model for lack of a sign-in prints an
  `assistant` message whose `message.model` is `<synthetic>` and whose one
  text block tells the user to run `/login` ("Not logged in · Please run
  /login", "Session expired. Please run /login to sign in again.", "Login
  expired · Run /login to sign in again, …"). It may carry
  `error: "authentication_failed"`, but not always.
- The turn's `result` then has `is_error: true` and the same text in
  `result`, with `subtype: "success"`.
- An expired or rejected credential may instead fail with
  `api_error_status: 401`. The probe run of 2026-12-06 showed that
  `result` carries an `api_error_status` field (`null` on success); a 401
  in it is assumed.

## Checking them

Use a throwaway configuration directory, so the user's own login is never
touched:

```sh
dir=$(mktemp -d)
CLAUDE_CONFIG_DIR=$dir claude auth status --json; echo "exit $?"
echo '{"type":"user","message":{"role":"user","content":[{"type":"text","text":"hi"}]},"parent_tool_use_id":null,"uuid":"00000000-0000-4000-8000-000000000001"}' \
  | CLAUDE_CONFIG_DIR=$dir claude -p --input-format stream-json \
      --output-format stream-json --verbose --replay-user-messages
```

With no credentials in `$dir` and no `ANTHROPIC_API_KEY` in the
environment, this is a signed-out Claude Code. Compare its output with the
assumed shapes above and with the stand-in
`crates/acp-adapter/tests/fixtures/claude/fake-claude-signed-out`, then
change the tests in `claude/auth.rs` first if they differ.
