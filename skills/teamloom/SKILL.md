---
name: teamloom
description: Operate teamloom for multi-host persistent AI Engineer daemon orchestration (Claude Code, Antigravity CLI, Codex CLI), English-only Duplex A2A messaging, Symphony pools, CAS Scrum Kanban, and Verus-verified PR circuit breakers.
---

# TeamLoom · PM Control Plane & Persistent Multi-Team Orchestrator

Use `teamloom` to coordinate persistent background AI Engineer seats (`pm-header`, `pm-pair`, `builder`, `pr-verifier`, `delivery-reviewer`) across local and SSH hosts.

## Core Commands

```sh
# 1. Inspect live seats, Kanban sprints, Symphony items, and PR circuits
teamloom status

# 2. Register or inspect seats
teamloom swarm upsert --team pm-header-01 --role pm-header --host workstation --client agy
teamloom swarm upsert --team pm-pair-01 --role pm-pair --host worker-01 --client claude

# 3. Send English-only Duplex A2A envelopes (--body-file avoids shell expansion)
# --wake queues a notice. Terminal delivery requires an operator-pinned server --wake-config.
teamloom a2a send --from pm-header-01 --to builder-api --kind dispatch \
  --idempotency-key sprint1:api --subject "Deliver API workflow package" --body-file brief.en.md --wake

# 4. Pull unread A2A mail with crash-safe visibility lease
teamloom a2a inbox --team builder-api --unread --lease-ms 60000

# 5. Pair the read-only browser Kanban & Swarm cockpit (/board)
teamloom board approve <12-hex-code>
```
