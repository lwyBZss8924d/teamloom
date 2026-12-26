# TeamLoom Architecture & Constitutional Specification

`teamloom` is a 100% Rust PM control plane for persistent heterogeneous AI Engineer teams (`claude`, `agy`, `codex`, `codex-test`, `codex-cloud`), combining multi-host daemon orchestration, an English-only Duplex A2A message queue, unified Symphony pool/worktree scheduling, compare-and-set Scrum Kanban boards, and Verus formally verified anti-trap governance laws.

> Note: `teamloom` is an agent-team orchestration and PM control plane; it is unrelated to the [`tokio-rs/loom`](https://github.com/tokio-rs/loom) concurrency permutation testing crate.

## 1. Constitutional Anti-Trap Laws (`LAW-01..LAW-04`)

- **`LAW-01` · Review-Round Objection Circuit Breaker (`max_objections = 2`)**:
  - CI checks bind to the exact 40-hex commit `head_sha`, whereas independent `verifier` and `delivery` review verdicts bind to `git patch-id --verbatim`.
  - Clean base syncs (`new_head_sha != head_sha` with identical verbatim `patch_hash`) reset CI only and preserve existing review verdicts without burning an objection round.
  - Review the whole patch. Use `teamloom scrum review --report-file review.md` with the usual review arguments or supply its SHA-256 through `--report` (HTTP field `report`). The service stores the digest and binds it to the PR, patch, gate, reviewer and verdict. It cannot check report content. Replaying the same report returns the current state. Reusing it for a different decision or binding fails.
  - Only a fresh PASS report by the original reviewer can lift a HOLD. Accepting verifier residuals does not spend a repair grant. A new verifier HOLD report invalidates that acceptance.
  - When a patch returns after replacement, the service restores each gate's latest identified verdict and charges one objection for outstanding identified HOLDs. Legacy HOLDs without reports still block reassignment and cost one objection on the first fresh HOLD of the round. Legacy approvals do not carry over after patch replacement.
  - Objections increment once per review round receiving a `Hold` (including alternating `A -> B -> A` patches) and trip `TrippedGateLoop` immediately on the `Hold` that exceeds `max_objections`, committing the tripped state durably before returning HTTP `409`.
  - Only an independent `pm-pair` Judge or human `operator` may issue bounded `judge_grant_next_round` (single-round grant), `judge_accept_residuals(patch_hash)` (waives `verifier` `Hold` for that exact patch only, never CI or `delivery`), or `abandon`.
- **`LAW-02` · Permission vs. Repository Fact & Quota-Aware Routing**:
  - `request_merge_permit` gates merge permission; `observe_pr_merge` always records actual repository merges as `conforming` or `out_of_band` so the ledger never diverges from Git truth.
  - Reviewer routing (`select_reviewer_route`) automatically routes around runtimes in `quota_cooldown`, and expired cooldowns normalize automatically to `idle`.
- **`LAW-03` · Linearizable CAS Scrum Kanban**:
  - Every sprint mutation verifies `expected_version == current_version`, advances `version + 1`, clears stale `blocker`/`done_at_ms` fields, and preserves `done <= live_non_canceled <= total`.
- **`LAW-04` · Four-Eye Separation Re-Checked at Merge-Permit Time**:
  - Builder, active `pm-header`, independent `verifier`, and `delivery` reviewer must be distinct seats; `request_merge_permit` re-verifies four-eye independence against the live requester (preventing a reviewer who later rotated into `pm-header` from merging on their own earlier `PASS`) and forbids reassigning a reviewer while a gate holds `Hold` on the current patch.
- **`LAW-05` · Bounded Pair-PM Fast-Decision & Anti-Meta-Governance Pact (`max_pair_exchanges = 1`)**:
  - Pairing `pm-header` with `pm-pair` removes single-PM bottlenecks and catches factual errors quickly, and MUST NEVER degrade into multi-round bilateral PM ping-pong or meta-review paralysis (`teamloom_formal::pair_pact`).
  - **Single-Exchange Ceiling (`exchanges <= 1`)**: Every bilateral preflight, plan, or governance consultation settles in at most **one** single-pass response (`Propose -> 1-Pass Amend/Approve -> Execute`). Opening a second debate round returns `MetaLoopForbidden`.
  - **Deterministic Single-Step Tie-Breaking & Bounded SLA**: Amendments backed by objective repository command output (`git rev-parse`, `git patch-id --verbatim`, actual test exit status) take effect immediately (`AdoptedRepoBackedAmendment`); subjective disagreements without repository counter-evidence settle immediately in the same exchange to the smaller, reversible option (`SmallerReversibleDefault`). If a consultation exceeds its bounded SLA window (`<= 15 min`), `pm-header` settles via `DefaultGoSlaExpired` and proceeds.
  - **Asymmetric Authority & Product-First Non-Blocking Rule**: `pm-header` executes routine Swarm Map-Reduce dispatches, protected merges meeting `LAW-02`, and CAS Kanban flushes autonomously without asking `pm-pair` for routine permission; `pm-pair` acts only on tripped `LAW-01` circuits, single-pass preflight sanity checks, and assigned non-author `pr-verifier` reviews. Non-security/non-data-loss internal harness backlog items never block product PR delivery.

### Pinning a handoff and a review

Read `leader_epoch` from `teamloom status` once when accepting an assignment. Keep that value for all writes in the assignment via `--expected-epoch`, `TEAMLOOM_EXPECTED_EPOCH` or the HTTP header `X-TeamLoom-Expected-Epoch`. A mismatched pin returns HTTP 409 inside the SQLite write transaction. Stop and reconcile ownership on conflict. Automatically refreshing a stale script's pin defeats fencing. For compatibility, unpinned operator calls still work unless the server runs with `--require-operator-epoch`. This protects the HTTP API. Local database access is trusted separately.

Configure `teamloom server --git-dir /path/to/project.git` (or `TEAMLOOM_GIT_DIR` on the host) to derive `scrum register` and `scrum sync-head` patch IDs from an existing local bare repository. Fetch both commit objects before submitting their full SHA-1 IDs. The server streams a binary-capable diff of the exact base and head into `git patch-id --verbatim` without fetching. A missing commit, empty patch or disagreement with caller evidence fails closed. Without a configured repository, callers supply `--diff-file`. Use the matching `scrum review --verifier` (default) or `--delivery` selector with the reviewer's own seat credential.

### Repository observations and gate ownership

A header or operator registers a change for a distinct builder. Supply both
`--verifier-team` and `--delivery-team` to restrict the two gates to designated seats.
Omit both to select by live role. The registration carries advisory evidence. Before any
review, CI or permit, the repository reporter must run `scrum sync-head` or `scrum reconcile`.
A first sync of a legacy database clears unsigned approvals, CI and waivers while retaining
the objection history. Even a byte-identical registration needs this first sync.

Run the server with a distinct `TEAMLOOM_REPOSITORY_TOKEN` to restrict reporting to a dedicated
adapter. Present that value to the reporter client via `TEAMLOOM_TOKEN`. It can attest heads,
CI and repository outcomes. It cannot administer seats, sign reviews or send messages.
If the server has no reporter token, an explicit operator sync remains available for legacy
installs. The operator cannot sign a review, send a message or acknowledge one for a seat.
An existing reviewer may withdraw approval with a HOLD after changing roles. The service
checks both live review roles again before granting a permit.

Each control plane tracks one target branch. Report a target movement using
`scrum observe-target --target-tip-sha SHA` (HTTP `POST /api/scrum/observe-target` with
`target_tip_sha`) or add `--target-tip-sha` to `sync-head` for a single transactional update.
Only these explicit observations and recorded merges advance the target in audit order.
A PR base alone never moves it. GitHub reconciliation reports the target and uses the
bare mirror's merge base to distinguish a behind head from one containing the tip.
A stale PR keeps its review history and needs a current base before merging.

For GitHub, point a trusted reporter at the repository corresponding to the server's
pre-populated bare mirror. Run `teamloom scrum reconcile --repo OWNER/NAME --pr NUMBER`
after a push, review, CI update or merge. This invokes [gh api](https://cli.github.com/manual/gh_api)
and imports one snapshot. An open PR's check rollup must refer to its exact head. Missing,
partial (more than 100 contexts) or inconclusive results stay pending unless a failure is known.
The rollup excludes TeamLoom's own commit status. A confirmed merge records the actual commit.
A closed PR alone does not resolve a merge attempt. Supply `--permit-id` to report a confirmed
merge queue entry for that permit.

GitHub writes require `--publish`. That flag posts a [commit status](https://docs.github.com/en/rest/commits/statuses#create-a-commit-status)
named `teamloom/review` for the observed open head. A tripped circuit or unresolved HOLD
reports failure. Green requires eligible independent reviewers and passing gates. This
observational status issues no permit. Configure any required branch checks separately.
The caller schedules subsequent reconciliations and updates the mirror.

## 2. Unified Symphony & PR Circuit Single-Truth View

Instead of maintaining duplicate `Review / Ci / Merge` state machines across Symphony and PR Circuits, `teamloom-symphony` derives the 7-phase PR Symphony view (`Prepare -> Join -> Review -> Ci -> Merge -> Lab -> Accept`) directly from the linked `CircuitState` via Verus-verified `derive_pr_symphony_phase`, while enforcing pool capacity ceilings, time budgets, lease-timeout `Uncertain` fencing, verified `Recover`, and `Accept`/`Invalidate` point accounting.

## 3. Duplex A2A Queue & Durable Signal/Replay Engine

- **English-Only Autonomous Envelopes & Secret Guard**: Rejects CJK text in autonomous agent envelopes, ASCII/C1 control and bidi spoofing characters, CLI-flag-like identifiers, path traversal, and credential patterns (1Password secret URIs, GitHub personal access tokens, provider API secret keys, AWS access key IDs, PEM private keys, and JWT bearer tokens).
- **Role-Seat & Direct-Team Addressing**: Messages addressed to `pm-header` or `pm-pair` follow seat handoffs without mutating the immutable `envelope_sha256`. `Dispatch` messages can only be settled by a `Result` or `Decision` reply—never by a pure `Ack` or `Progress` update.
- **Durable Signals & Replay Journal**: Synthesizes `@earendil-works/pi-durable` early-signal buffering, single-use signal keys, payload-mismatch conflict detection, `restart_limit` fault breaking, and `args_hash_u64` deterministic Code-Mode step replay.

## 4. Board access and project archives

The read-only cockpit at `/board` (also `/`) normally requires a paired browser to read
`/api/board/state`. Use `teamloom server --allow-unauthenticated-lan-board` only on a
trusted network where **every direct LAN client may read all projects**. The option
allows TCP peers on loopback or RFC 1918 networks to read the same redacted view.
It does not authorize mutations or change the separate `--allow-insecure-lan`
requirement for non-loopback binds. Forwarded requests and connections without
peer information still require pairing. Do not expose the option through a reverse
proxy that hides the original peer. Keep sensitive text out of card content even
with redaction enabled.

As operator, group existing sprint scopes and inspect the selection before freezing
it. The following commands use two existing scopes.

```sh
teamloom kanban project --project spring --scope build --scope validation
teamloom kanban list --project spring
teamloom kanban project --project spring --freeze
```

The CLI uses `POST /api/kanban/project` with `project`, `scopes` and `freeze`.
Groups are additive and each sprint belongs to at most one project. A freeze is
permanent. It blocks further bindings, card changes and scoped teamwork run
writes. Finish outstanding work before freezing. Existing unassigned sprints
remain visible in the all-projects view. Use `/board?project=spring` for a filtered
view. Project selection filters sprints and linked PRs. Seats, laws and system
counters are global.

### Separate the viewer from the control service

Keep the control API on loopback. To serve only the dashboard on a second
address, specify a concrete address, the viewer opt-in and any additional
allowed Host names including ports. Use a trusted private network. Direct
clients on this network can see all projects.

```sh
teamloom server --require-existing --bind 127.0.0.1:47492 \
  --board-bind 127.0.0.1:47490 --board-host localhost:47490 \
  --allow-unauthenticated-lan-board
```

On the second socket only GET and HEAD are allowed. The control API retains
its own authentication. Use `--require-existing` for restarts after a backup,
and compare the epoch and latest event digest before enabling writers.
A file existence check cannot distinguish an old database from the right one.

Set `TEAMLOOM_VIEWER_URL=http://127.0.0.1:47490` in a dedicated viewer
environment to use `teamloom board view` or the optional Tern block.
The command ignores control credentials and never opens a database.
Keep secrets out of the terminal daemon environment. The plugin only reads
the projection. It cannot sign a review, submit an order or prove that an
agent accepted a request.

### Merge attempts and recovery

Treat `scrum merge-permit` as a write. Request it once with the freshly
observed head. Store the returned permit ID before making the repository
request. A timeout requires reconciliation. A queued operation retains the
slot. The repository reporter can submit `scrum merge-result` with the exact
PR, head, permit ID and `--result not_merged` only after confirming failure.
Observe an actual merge even if it occurred outside the procedure. A permit
on its own never changes a branch. Only one repository and one target
branch should use a ledger.

Use `teamloom retro` to compare linked waves. The elapsed times end at the
first recorded observation. Initial repository attestation is excluded from
patch reuse. Global and per-sprint denominators are separate. Counts describe
recorded events and cannot independently certify compliance with a playbook.

### Native sessions and passive notifications

Enable `server --require-review-session` for persistent teams. When starting
or replacing a reviewer, register the observed native session on the seat.
Pass it to `scrum review --session-id` or set `TEAMLOOM_SESSION_ID` for that
request. A mismatch is always refused. The audit records the supplied session
within the same transaction. This links a verdict to a seat's declaration.
It cannot authenticate an individual process using a shared credential.
Historical entries retain their original evidence.

For a busy worker, `teamloom a2a notice` returns up to twenty unread sequence
numbers for the authenticated seat without leasing anything. A trusted local
hook may show those numbers on the next turn. Fetch the corresponding inbox
items deliberately. Hook failure should leave ongoing work undisturbed.
