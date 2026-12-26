# TeamLoom roadmap

The primary interface is the CLI. A team takes responsibility for an outcome,
including its tests and handoff. Operators review exceptions and integrations.
The dashboard lets a person see work without joining an agent session.

## 0.3

- [Schedule independent lanes](PLANNING.md) across preconfigured hosts.
  Preview a dependency graph before starting clients. Reserve resources through
  the scheduler and use its receipts to recover unfinished work.
- [Check the destination before waking a seat](WAKE-RELAY.md).
  Keep the durable inbox authoritative when delivery is uncertain.
- [Distinguish review, permission and observation](SPEC.md). Bind evidence to
  repository facts. Reconcile an interrupted merge before requesting another.
- Serve a separate read-only board and archive finished projects. Review elapsed
  times and the size of the sample before adjusting team size.
- Protect inputs still referenced by open cards. Scan the entire
  [outgoing range](RELEASE-CHECKS.md) before publishing.

## Evidence to collect next

1. Compare a serial run with a parallel run of the same graph. Record elapsed
   time, eligible width, peak concurrency, attempts and rejected handoffs.
   Keep provider submissions separate from finished tasks.
2. Replay failures at the boundaries between a process, a durable signal and a
   repository write. Track cases needing human repair by cause.
3. Validate client-specific input state before enabling more automatic wake
   routes. A quiet terminal can still contain a draft.
4. Extend repository isolation before serving unrelated repositories in one
   process. Board projects group sprints. PR numbers, merge slots, roles and
   repository policy currently belong to the whole database.

See [Symphony](https://github.com/openai/symphony/blob/main/SPEC.md) for the
workspace and reconciliation model and [Agensh](https://github.com/microsoft/Agensh)
for shared observations and division of work. Neither is a runtime dependency.
