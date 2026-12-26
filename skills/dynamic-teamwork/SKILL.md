---
name: dynamic-teamwork
description: Run replay-safe Map-Reduce multi-host AI Engineer daemon workflows (`dynamic_teamwork`) over Duplex A2A and durable signal parking without shell polling loops.
---

# `/dynamic-teamwork` · Multi-Host Map-Reduce Swarm & Durable Signals

Assign whole-deliverable SDLC packages to persistent `claude`, `agy`, and `codex` daemon threads across hosts and park on typed completion signals:

1. **Whole-Deliverable Ownership**:
   - Give each domain builder one isolated worktree (`WORKFLOW.md` `worktree_root/<issue_id>`) owning implementation, tests, branch push, and A2A `result` delivery.
2. **Replay-Safe Dispatch & Park (`dynamic-teamwork`)**:
   ```sh
   teamloom dynamic-teamwork --plan-file plan.json
   ```
   - Uses `durable_journal` (`args_hash_u64`) so PM seat handoffs or restarts never emit duplicate dispatches, and parks the run task in `sleeping` (`WaitPolicy::All`) until every lane delivers its typed completion signal.
3. **Quota-Aware PM Seat Handoff**:
   ```sh
   teamloom swarm handoff --role pm-header --from pm-header-codex --to pm-header-agy
   ```
   - Bumps `leader_epoch` atomically and allows `pm-pair` or `operator` to initiate an emergency handoff to a third seat whenever `pm-header` enters `quota_cooldown`.

The one-shot `teamloom swarm plan --file PLAN` path previews a process graph.
Use `--execute` for authorized runs. Do not replay it as a durable dispatch.
For journaled runs, a `lane_done` signal only settles the wait. Tie each
result to the original dispatch, confirm the source revision, verify the
artifact and record independent acceptance before integration. Treat a
cloud submission as pending.
