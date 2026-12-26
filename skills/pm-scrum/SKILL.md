---
name: pm-scrum
description: Operate teamloom Anti-Trap Scrum PR Gate-Loop Circuit Breakers (LAW-01..LAW-04), verbatim-patch review provenance, bounded pm-pair Judge overrides, and immediate CAS Kanban updates.
---

# `/pm-scrum` · Anti-Trap PR Circuit Governance

Prevent multi-agent PR review ping-pong loops, serialization stalls on strict-branch rebases, and self-approval defects:

1. **Objections Count Review Rounds, Not Clean Base Syncs (`LAW-01`)**:
   - CI status binds to the exact 40-hex commit `head_sha`; reviewer verdicts bind to `git patch-id --verbatim`.
   - Rebasing onto an advancing base branch with an identical verbatim patch resets CI only and preserves independent review `PASS` verdicts.
   - When review objections exceed `max_objections` (default `2`), the circuit commits `tripped_gate_loop` before returning HTTP `409`.
2. **Bounded Judge Exit Paths (`pm-pair` or `operator`)**:
   - `judge-grant`: authorizes exactly one additional remediation round.
   - `judge-accept-residuals`: waives a `verifier` `Hold` for that exact `patch_hash` (never waiving CI or delivery review).
   - `abandon`: cleanly closes an unmerged PR circuit so no work item is ever trapped in a dead end.
3. **Repository-Truth Merge & Immediate Kanban Flush (`LAW-02`, `LAW-03`, `LAW-04`)**:
   - After a trusted head sync and two independent reviews, request `merge-permit` once (re-verifying four-eye independence against the live `pm-header`), record `observe-merge` (`conforming` vs `out_of_band`), and flush `teamloom kanban upsert-card`.

Store the returned permit ID with the exact head. If the response is lost, reconcile the repository before retrying. A queued merge retains the permit. Use the original review digest for retries and a fresh signed report for corrections.
