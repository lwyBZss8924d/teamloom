# Planning work with TeamLoom

## Inspect capacity before claiming

Use authenticated `teamloom symphony pools`, `teamloom symphony next` and
`teamloom symphony evo-trend`. The equivalent GET routes are
`/api/symphony/pools`, `/api/symphony/next` and `/api/symphony/evo-trend`.
The board renders the same three projections.

- Register builder and review pools before claiming issues. Missing or
  mismatched pools grant no capacity. Each quota shows charged time, live lease
  time, remaining milliseconds and occupied slots. An uncertain worker still
  occupies a slot and accrues runtime until recovery confirms termination.
- Set `dependencies` on an issue to values like `["build", "release/check-docs"]`.
  Here `build` is a Symphony issue requiring accepted credit. The second key
  refers to card `check-docs` in sprint `release` and requires `done`. Cross-sprint
  references are explicit. Unknown keys give `dependency:<key>:missing`.
  Incomplete, cyclic and invalidated paths give `dependency:<key>:pending`.
- `next` is the first eligible issue in ascending key order. It is a read-only
  observation. Claim rechecks the live graph and capacity transactionally.
  HTTP applies the default workflow ceilings. An SDK caller can pass different
  limits when claiming.
- Trend rows show the latest snapshot of each sprint, ordered by last update.
  Canceled cards are excluded. Unestimated live work hides the points total.
  Use the board controls to compare completed or remaining work by cards or points.

## Register and amend an issue

An operator registers a plan with `teamloom symphony upsert-issue --file plan.json`
or `POST /api/symphony/issues`. Use distinct pool numbers. Repeating the same
plan returns the current item, including any live lease or acceptance. Different
contents for the same issue ID cause a conflict. Older databases without a
registration event can compare only the current item.

To attach a PR once or correct an unclaimed weight, use the current version.
Both edits require a backlog item. Weight changes stop at the first claim,
and a linked PR cannot be replaced.

```sh
teamloom symphony edit-issue --issue-id build --expected-version 1 --weight-points 3
teamloom symphony edit-issue --issue-id build --expected-version 2 --linked-pr 42
```

`POST /api/symphony/edit-issue` takes `issue_id`, `expected_version`, and the
fields to change (`weight_points`, `linked_pr`). An actual transition writes
one versioned audit event in the same transaction as the item.

A PR owns its review, CI and merge phases. Workers can claim its lab phase
only after the merge has been observed. An unavailable PR leaves review
pending. After the build, the server checks the claimant against the change
owner and every team that claimed preparation or join. An imported item
with no known builder or PR owner cannot be independently reviewed.
Use the holder's seat credential for completion and acceptance before its
lease expires. A timeout and recovery preserve the history of builders.

## Preview and run a trusted client graph

Save a plan like this in a private operator workspace with existing checkouts
and a working SSH alias. Define where producers write their artifacts and how
the reducer verifies them. Keep secrets and credential files out of the plan.

```json
{
  "max_parallel": 2,
  "lanes": [
    {"team":"docs","client":"codex-test","mode":"native","target":{"kind":"local"},
     "worktree":"/work/docs","brief_en":"Write the usage report to the shared build folder."},
    {"team":"unit","client":"claude","mode":"native","target":{"kind":"ssh","target":"worker-01"},
     "worktree":"/work/unit","brief_en":"Write the test report to the shared build folder."},
    {"team":"join","client":"codex","mode":"independent","target":{"kind":"local"},
     "worktree":"/work/join","needs":["docs","unit"],
     "brief_en":"Check both report revisions, then summarize the observed results."}
  ]
}
```

`teamloom swarm plan --file plan.json` validates the entire graph and prints
the launch arguments without the brief. Add `--execute` only to start workers.
This command runs on the CLI host even when a server URL is configured. There
is no HTTP process-launch endpoint. Use only trusted plans and trusted
executables on PATH. Commands run with the CLI user's privileges and normal
client approval settings. TeamLoom does not create machines or transfer tokens.

Each target admits up to 64 distinct teams. Set `max_parallel` from 1 to 64.
The executor fills slots as dependencies finish. It rejects missing parents,
cycles, repeated team keys and duplicate native sessions before the first launch.
Local and remote hosts must have their own installed and authenticated clients.
Use `session_id` to resume an existing `codex`, `codex-test`, `claude` or `agy`
session. Use `{"kind":"gce","project":"example","zone":"us-central1-a","instance":"worker-01"}`
for an existing Compute Engine host with noninteractive SSH configured. Cloud
clients use `"client":"codex-cloud"` for the primary profile or
`"client":"codex-test-cloud"` for the secondary profile. Set `"cloud_env":"example"`
for a fresh Cloud session. Each selects its own installed CLI and uses
`--cloud exec --env` without changing accounts or retrying on another profile.
Real execution can consume provider resources.

Choose the mode for each lane and check it in the preview.

- `native` forwards the brief without a prefix. The client decides how to use
  its configured workflows and subagents within existing permissions.
- `independent` requests one pass without workflows or subagents. Fresh Codex
  and Codex Test invocations also receive `--no-subagents`. Use this for isolated
  checks. Plans that omit the field retain this behavior.

Resuming a session preserves its previous settings. A prompt cannot enforce
isolation. The parallel limit counts launched lanes, excluding work delegated
inside a client. Briefs travel through stdin, with AgY receiving its prompt argument
on the target. Child output is discarded. Keep reports in the authorized
workspace. The command returns per-team process outcomes. Only `process_ok`
unlocks dependents. A successful Codex Cloud submission returns `submitted`
and needs independent completion evidence. Failed or blocked lanes cause a
nonzero CLI exit. No process result confers review approval or task acceptance.

This one-shot launch does not retry or journal external effects. Inspect
existing sessions before rerunning a plan. For persistent delivery and durable
replay through registered seats, use `dynamic-teamwork` and its signal journal.

## Reducing results

One portable convention is an immutable file at
`reports/<run>/<team>.json` relative to a shared root. Mounts may differ
between hosts. A producer records the run, team, attempt, input revision,
artifact reference and digest, test command and observed outcome. Keep the
artifact and any local paths in the private workspace.

The reducer checks the expected set of teams and revisions, resolves the
references within the shared root, recomputes digests and validates the
result. Preserve incomplete and negative results for inspection. A lane
signal wakes the coordinator even if its delivered work fails acceptance.
