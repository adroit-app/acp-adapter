# Configured account status

An embedding client can read a Claude Code or Codex account's sign-in state
through its configuration's `auth_status()` method. The native program,
environment, global arguments and account home are the ones that configuration uses for its
sessions. The read opens no conversation or thread and initiates no login.
The Codex read does not request a token refresh. Cancelling a read stops its
native child process.

The result is `auth::SignIn`: `SignedIn` when credentials are configured or
the selected provider needs none, `SignedOut` when the provider reports
required credentials are absent, and `Unknown` when the native check fails,
times out or cannot be read. Configured credentials may still be expired
or rejected when a turn reaches the service. An unknown result must not be
presented as a missing login.

The result contains no account identity, token or credential contents. Its
JSON representation is respectively `"signed_in"`, `"signed_out"` or
`"unknown"`. The existing `claude::auth::SignIn` path remains available.
