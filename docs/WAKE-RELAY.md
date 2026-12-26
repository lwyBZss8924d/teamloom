# Tern wake relay

Sending an A2A message with `--wake` queues a terminal notice. The inbox stays usable
without terminal access. **Upgrade note**: the server no longer picks an SSH host from
a seat record or tries a same-named tmux pane on failure. Terminal delivery requires
an explicit route, even on localhost.

Use dedicated agent panes with no human sharing. Store a private JSON array outside
the shared workspace, and pass its path to `teamloom server --wake-config PATH`.
For example, replace the following sample values with the registered team, host,
native session and numeric Tern pane.

```json
[
  {"team":"author","host":"workstation","session_id":"author-session","pane_id":"42",
   "transport":{"kind":"local"}},
  {"team":"reviewer","host":"worker","session_id":"review-session","pane_id":"43",
   "transport":{"kind":"ssh","target":"trusted-worker"},"restart_limit":2}
]
```

The operator controls SSH aliases and known hosts. The destination must provide
`tern` on the noninteractive PATH. Restart the server to change bindings. A route
polls every five seconds and requires a unique matching pane on an active or idle
seat. Role mail follows the current role holder. Expired, settled and leased
messages are skipped.

The relay recognizes empty agent prompts (❯, › and ») and requires an editor frame
for the ambiguous ASCII > prompt. A busy or ambiguous prompt defers delivery. The relay rechecks the capture before
typing and requires the exact notice echo before sending Enter. It never pastes
message bodies. Tern cannot make capture and typing atomic. Do not reuse a pinned
pane for other programs. A crash or ambiguous send after reservation leaves the
message pending for manual inbox reconciliation and prevents duplicate submission
to the same team and session. Check `teamloom events` for wake reservations and
results. No screen contents are recorded.

Stream recovery defaults to off. A positive `restart_limit` allows that many attempts
over the lifetime of the registered team and session, including across restarts.
Only the recognized terminal diagnostic “API Error: The response stopped arriving.”
immediately preceding an empty prompt triggers a fixed resume request. A new attempt
requires an intervening clean prompt. Mail takes priority. This is a screen-based
heuristic, so enable it only for trusted sessions where retrying work is safe.
