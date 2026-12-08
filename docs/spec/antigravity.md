# Antigravity CLI

Antigravity CLI runs through its official ACP server behind the shared
adapter ([acp.md](acp.md)), from `acp-adapter antigravity` or
`acp_adapter::antigravity::adapter`. Capabilities come from the running
agent rather than a fixed profile.

The adapter uses the user's Antigravity settings and cached sign-in.
Its configuration can select the executable, append agent arguments and
set the environment for every start, including terminal sign-in
([environment.md](environment.md)).

Clients can use the sign-in methods Antigravity handles through ACP.
Clients supporting terminal authentication are also offered a terminal
sign-in that reruns the adapter with `--login`. This signs in through
Antigravity's own terminal flow and exits instead of serving ACP.
