---
project: example-service
mode: active_build
worktree_root: workspaces
lease_ms: 1800000
active_per_pool: 4
active_all: 12
open_trees: 16
final_check_wip: 4
merge_queues: 1
lab_slots: 2
---

# TeamLoom Symphony Work-Item Assignment

Execute whole-deliverable SDLC ownership for **{{ issue_id }}** (`{{ title }}`) during phase **{{ phase }}** inside isolated worktree `{{ worktree }}`.

1. Implement and verify changes with discriminating unit and integration tests.
2. Record your completion receipt and reply over Duplex A2A (`teamloom a2a send --kind result`).
3. Do not self-approve or bypass `LAW-01..LAW-04` PR gate-loop circuit breakers.
