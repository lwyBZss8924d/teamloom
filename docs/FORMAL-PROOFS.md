# TeamLoom Verus Formal Verification Matrix

All state-machine kernels in [`crates/teamloom-formal`](../crates/teamloom-formal/src/lib.rs) are proved using **Verus** (`0.2026.11.22.1ce6a59`, `vstd = "=0.0.0-2026-11-22-0344"`, `z3 = 4.16.0`) prior to production coding under:

```sh
cargo verus focus -p teamloom-formal --fwd-verus-args-to roots -- --no-cheating
```

## Proof Hygiene Guarantees

1. **Total Exported Functions (`Zero requires`)**: Every `pub fn` in `teamloom-formal` has **zero `requires` clauses**, validating all inputs explicitly and returning typed `Result` / rejection variants so unverified callers cannot violate preconditions.
2. **Non-Vacuity Reachability Witnesses**: `witness_circuit_reachable_states` and `witness_emergency_handoff_non_vacuous` construct concrete execution traces inside Verus reaching `Open`, `Remediating`, alternating-patch `TrippedGateLoop`, `JudgeAcceptResiduals`, `Conforming` merge, `Abandoned`, and emergency `PmPair`-initiated third-seat handoffs.
3. **Adversarial Mutation Negative Controls**: Removing any critical guard (`round_has_objection` reset on patch change, owner self-merge guard, alphanumeric first identifier byte, `PmPair` self-promotion guard, or Symphony distinct-reviewer guard) fails Verus verification (`exit = 101`).

## Verified Modules & Properties (`158 verified, 0 errors`)

| Module | Safety & Liveness Obligations Proved |
|---|---|
| `circuit.rs` | `T1..T6`, `T11`, `T12`, `C1..C6`, `C8`, `N2`, `N8`, `I3`: review-round objection counting (including alternating `A -> B -> A` patches), `git patch-id --verbatim` review preservation across clean base syncs, stale commit/patch verdict rejection without head mutation, anti-shopping reviewer lock on `Hold`, four-eye re-check at merge-permit time, bounded Judge `grant_round` and grant-neutral `accept_residuals`, `observe_merge` `Conforming` vs `OutOfBand`, and `Abandon` exit. |
| `seat_handoff.rs` | `T7`, `C16`, `C18`, `N3`, `N4`, `I4`, `I5`: per-seat credential binding (`verify_seat_credential`), single active `pm-header`/`pm-pair`, monotonic `leader_epoch + 1` fencing, automatic `QuotaCooldown -> Idle` normalization, deadlock-free emergency handoff by peer PM seat or `Operator` when header hits quota, and quota-aware reviewer routing. |
| `a2a_guard.rs` | `T9`, `C8..C15`, `N1`, `N5..N8`, `I2`, `I12`: 40-hex Git OID loop check, alphanumeric-leading identifier check (`no --flags`, `no ..`), ASCII/C1/bidi rejector, CJK detector, confined relative path validator, attachment SHA-256 immutability, sender-scoped idempotency conflict detection, TTL + crash-safe visibility lease, and role-seat / `Result`-only `Dispatch` settlement. |
| `symphony.rs` | Single-truth 7-phase PR view derived from `CircuitState` (`derive_pr_symphony_phase`), `builder_pool != review_pool` separation, concurrency & time-budget ceilings, lease-timeout `Uncertain` fencing, termination-verified `Recover`, and `Accept`/`Invalidate` point accounting. |
| `kanban_cas.rs` | `LAW-03`, `I11`: linearizable CAS `seq + 1`, `Blocked`/`Done` field hygiene, and loop-verified `done_count <= total_non_canceled <= len`. |
| `durable.rs` | `T10`, `I1`, `I2`: total (`requires`-free) early-signal buffering, `WaitPolicy::{Any, All}` park/wake, single-use signal keys, duplicate vs payload-mismatch conflict detection, deadline expiry, and saturating `restart_limit` fault breaker. |
| `review.rs` | Exact retry and binding conflict treatment, required evidence for a correction, and one objection for an identified rejected patch on return. The witness covers two simultaneous objections and a trip. Digest computation, full tuple comparison and persistence are tested outside Verus. |
| `wake.rs` | Unique authorized route and idle/active seat, exact latest input and no blockers, wake priority and a persistent retry budget charged once per observed stream-error edge. Screen parsing, terminal I/O and database persistence are tested outside the proof. |
| `journal.rs` | `T8`, `C7`, `N10`: deterministic `args_hash` Code-Mode replay journal (`Miss | HitCached | DivergenceConflict`), bilateral `pm-header` + `pm-pair` monotonic law ratification, and absorbing terminal `teamwork_runs`. |
| `permit.rs` | Exclusive pending merge, stale base rejection, exact failed-attempt release and observed conformity. |
| `planning.rs` | Dependency readiness, capacity and bounded admission. |
| `repository.rs` | Initial attestation, session matching, role eligibility and publication failure decisions. |
| `resources.rs` | Resource protection while a referencing card remains open. |
