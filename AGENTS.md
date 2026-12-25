# AGENTS.md · TeamLoom Repository Engineering Contract

This repository (`teamloom`) is a 100% safe Rust + Verus formally verified PM control plane for persistent heterogeneous AI Engineer teams (`codex`, `claude`, `agy`), Duplex A2A messaging, unified Symphony worktree/pool scheduling, and compare-and-set Scrum Kanban boards.

All human and AI Engineers working in this repository MUST follow [`CONTRIBUTING.md`](CONTRIBUTING.md), [`docs/SPEC.md`](docs/SPEC.md), and the rules below.

## 1. Mandatory 3-Stage Formal-First Order (`Verus -> Rust -> Tests`)

Never modify or invent governance, circuit-breaker, seat-handoff, A2A-guard, Symphony, Kanban-CAS, or durable-signal state transitions directly in unverified crates:

1. **Stage 1 — Formal Proof First (`crates/teamloom-formal`)**:
   - Specify and prove the transition in `crates/teamloom-formal` first.
   - **Zero `requires` on `pub fn`**: Every exported function in `teamloom-formal` must be **total** (no `requires` clauses) so unverified callers cannot violate preconditions.
   - **No Cheating**: Verify with `cargo verify-formal` (`--locked --check-toolchain -- --no-cheating`). Zero `admit`, `assume`, or `external_body` escapes.
   - **Witness & Mutation Check**: Prove non-vacuous reachability via `witness_*` functions and verify that mutating any new guard causes Verus to fail (`exit = 101`).
2. **Stage 2 — Google Rust Style Implementation**:
   - Follow the [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html): `max_width = 100` (`rustfmt.toml`), `unsafe_code = "forbid"`, `///` rustdocs on all `pub` items, structured `thiserror` error types, and zero `.unwrap()` / `todo!()` / `dbg!()` in production code.
   - Call `teamloom-formal` functions directly rather than duplicating transition branches.
3. **Stage 3 — Formal-Derived Regression & Oracle Tests**:
   - Add deterministic conformance, crash-recovery, and reference-oracle property tests in `crates/teamloom-core/tests/` and `crates/teamloom-server/tests/`.

## 2. Canonical Verification Commands (`.cargo/config.toml`)

Bootstrap pinned tools (`Rust 1.100.0` + `Verus 0.2026.11.22.1ce6a59` + `Z3 4.16.0`) if missing:

```sh
./scripts/bootstrap-dev-tools.sh
```

Run the full verification gate before committing or opening a PR:

```sh
cargo fmt-check
cargo verify-formal
cargo lint
cargo test-all
```

If modifying [`plugins/tern-teamloom`](plugins/tern-teamloom) on a host with `tern` installed, verify Luau types without committing generated `tern.d.luau` files.

## 3. Strict Public Open-Source Boundary

`teamloom` is a standalone open-source repository. Never commit private project names, internal LAN IP addresses, workstation usernames/paths, session IDs, or secret manager URIs, personal access tokens, provider API keys, or PEM keys. `crates/teamloom-core/tests/hygiene_zero_leak.rs` enforces this automatically on every `cargo test-all` run.

## 4. Pair-PM Anti-Meta-Governance Operating Rules (`LAW-05`)

When `pm-header` and `pm-pair` co-manage a project with `teamloom`:

1. **Max 1 Bilateral Exchange (`exchanges <= 1`)**: Plan/preflight consultations follow `Propose -> Single-Pass Amend/Sign -> Execute` (`teamloom_formal::pair_pact`). Never spawn multi-round adversarial workflows on plans, prose rulings, or governance meta-discussions.
2. **15-Minute Single-Pass SLA & Product Priority**: `pm-pair` preflight checks must complete in a single pass within 15 minutes; product PR delivery (`PR -> dev`) never pauses for non-security internal harness enhancements (file those asynchronously as backlog cards).
3. **Asymmetric Execution vs. Exception Adjudication**: `pm-header` dispatches lanes, merges PRs satisfying `LAW-02`, and flushes CAS Kanban cards without routine co-signature bottlenecks; `pm-pair` adjudicates tripped `LAW-01` circuits, performs 1-pass factual preflight checks, and resolves factual ties strictly by repository evidence (`git` / test exit codes) or defaults immediately to the smaller reversible diff.
