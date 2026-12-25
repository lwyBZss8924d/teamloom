# TeamLoom Architecture & Constitutional Specification

`teamloom` is a 100% Rust PM control plane for persistent heterogeneous AI Engineer teams (`claude`, `agy`, `codex`, `codex-test`, `codex-cloud`), combining multi-host daemon orchestration, an English-only Duplex A2A message queue, unified Symphony pool/worktree scheduling, compare-and-set Scrum Kanban boards, and Verus formally verified anti-trap governance laws.

> Note: `teamloom` is an agent-team orchestration and PM control plane; it is unrelated to the [`tokio-rs/loom`](https://github.com/tokio-rs/loom) concurrency permutation testing crate.

## 1. Constitutional Anti-Trap Laws (`LAW-01..LAW-04`)

- **`LAW-01` · Review-Round Objection Circuit Breaker (`max_objections = 2`)**:
  - CI checks bind to the exact 40-hex commit `head_sha`, whereas independent `verifier` and `delivery` review verdicts bind to `git patch-id --verbatim`.
  - Clean base syncs (`new_head_sha != head_sha` with identical verbatim `patch_hash`) reset CI only and preserve existing review verdicts without burning an objection round.
  - Objections increment once per review round receiving a `Hold` (including alternating `A -> B -> A` patches) and trip `TrippedGateLoop` immediately on the `Hold` that exceeds `max_objections`, committing the tripped state durably before returning HTTP `409`.
  - Only an independent `pm-pair` Judge or human `operator` may issue bounded `judge_grant_next_round` (single-round grant), `judge_accept_residuals(patch_hash)` (waives `verifier` `Hold` for that exact patch only, never CI or `delivery`), or `abandon`.
- **`LAW-02` · Permission vs. Repository Fact & Quota-Aware Routing**:
  - `request_merge_permit` gates merge permission; `observe_pr_merge` always records actual repository merges as `conforming` or `out_of_band` so the ledger never diverges from Git truth.
  - Reviewer routing (`select_reviewer_route`) automatically routes around runtimes in `quota_cooldown`, and expired cooldowns normalize automatically to `idle`.
- **`LAW-03` · Linearizable CAS Scrum Kanban**:
  - Every sprint mutation verifies `expected_version == current_version`, advances `version + 1`, clears stale `blocker`/`done_at_ms` fields, and preserves `done <= live_non_canceled <= total`.
- **`LAW-04` · Four-Eye Separation Re-Checked at Merge-Permit Time**:
  - Builder, active `pm-header`, independent `verifier`, and `delivery` reviewer must be distinct seats; `request_merge_permit` re-verifies four-eye independence against the live requester (preventing a reviewer who later rotated into `pm-header` from merging on their own earlier `PASS`) and forbids reassigning a reviewer while a gate holds `Hold` on the current patch.

## 2. Unified Symphony & PR Circuit Single-Truth View

Instead of maintaining duplicate `Review / Ci / Merge` state machines across Symphony and PR Circuits, `teamloom-symphony` derives the 7-phase PR Symphony view (`Prepare -> Join -> Review -> Ci -> Merge -> Lab -> Accept`) directly from the linked `CircuitState` via Verus-verified `derive_pr_symphony_phase`, while enforcing pool capacity ceilings, time budgets, lease-timeout `Uncertain` fencing, verified `Recover`, and `Accept`/`Invalidate` point accounting.

## 3. Duplex A2A Queue & Durable Signal/Replay Engine

- **English-Only Autonomous Envelopes & Secret Guard**: Rejects CJK text in autonomous agent envelopes, ASCII/C1 control and bidi spoofing characters, CLI-flag-like identifiers, path traversal, and credential patterns (1Password secret URIs, GitHub personal access tokens, provider API secret keys, AWS access key IDs, PEM private keys, and JWT bearer tokens).
- **Role-Seat & Direct-Team Addressing**: Messages addressed to `pm-header` or `pm-pair` follow seat handoffs without mutating the immutable `envelope_sha256`. `Dispatch` messages can only be settled by a `Result` or `Decision` reply—never by a pure `Ack` or `Progress` update.
- **Durable Signals & Replay Journal**: Synthesizes `@earendil-works/pi-durable` early-signal buffering, single-use signal keys, payload-mismatch conflict detection, `restart_limit` fault breaking, and `args_hash_u64` deterministic Code-Mode step replay.
