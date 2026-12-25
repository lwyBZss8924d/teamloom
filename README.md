# teamloom

**teamloom: a PM control plane for persistent agent teams, with duplex A2A, unified Symphony Kanban orchestration, and formally verified delivery rules.**

> Note: `teamloom` is an orchestration control plane for persistent AI coding-agent teams and is unrelated to the [`tokio-rs/loom`](https://github.com/tokio-rs/loom) concurrency permutation testing library.

## Overview

`teamloom` weaves persistent heterogeneous AI Engineer CLI threads (`claude`, `agy`, `codex`, `codex-test`, `codex-cloud`) across local and SSH hosts into a disciplined, low-friction software delivery system without micromanagement tax or infinite PR gate loops:

- **Formally Verified Governance Kernel ([`crates/teamloom-formal`](crates/teamloom-formal))**: 100% proved with [Verus](https://github.com/verus-lang/verus) (`94 verified, 0 errors`, `--no-cheating`, zero `requires` preconditions on exported functions, reachability witnesses, and mutation negative controls).
- **Multi-Host Heterogeneous CLI Swarm Composer ([`crates/teamloom-core`](crates/teamloom-core))**: Manages persistent background daemon threads over `Tern` (`tern wait --until idle=MS`) and `tmux` across local and SSH hosts, with per-seat Bearer credentials and monotonic epoch-fenced `pm-header` / `pm-pair` quota handoffs.
- **English-Only Duplex A2A Queue & Shared Artifacts**: Structured, non-interactive agent-to-agent messaging with role-seat addressing, sender-scoped idempotency, crash-safe visibility leases, SHA-256 immutable shared artifacts, secret/control-character/flag-injection guards, and `Result`-settled dispatches.
- **Unified Symphony Orchestrator & CAS Scrum Kanban ([`crates/teamloom-symphony`](crates/teamloom-symphony))**: `WORKFLOW.md` policy loader, isolated per-issue worktree paths, single-truth 7-phase PR projection derived directly from the PR circuit (`Prepare -> Join -> Review -> Ci -> Merge -> Lab -> Accept`), builder/reviewer pool separation, lease-timeout `Uncertain` fencing, and compare-and-set Scrum Kanban boards.
- **Durable Signals & Replay-Safe SDK**: Synthesizes `@earendil-works/pi-durable` early-signal buffering, single-use signal keys, `restart_limit` fault breaking, and `args_hash` Code-Mode step journaling (`pm_scrum`, `dynamic_teamwork`, `durable_step`).
- **HTTP Control Plane, Paired Web Cockpit & Native Tern Plugin ([`crates/teamloom-server`](crates/teamloom-server), [`plugins/tern-teamloom`](plugins/tern-teamloom))**: Authenticated Axum REST API, 12-hex one-time CLI-approved read-only `/board` web cockpit, native Tern Luau block, and portable Agent Skills ([`skills/`](skills/)).

## Workspace Layout

- `crates/teamloom-formal` — Verus-verified state machines (`circuit`, `seat_handoff`, `a2a_guard`, `symphony`, `kanban_cas`, `durable`, `journal`).
- `crates/teamloom-symphony` — `WORKFLOW.md` loader, Symphony scheduler, and CAS Scrum Kanban engine.
- `crates/teamloom-core` — SQLite WAL durable ledger, secret/injection guards, multi-host CLI daemon runtime, and Rust SDK.
- `crates/teamloom-server` — Authenticated Axum HTTP server and 12-hex browser-paired `/board` cockpit.
- `crates/teamloom-cli` — `teamloom` single-binary CLI.
- `plugins/tern-teamloom` — Native `--!strict` Luau cockpit block for the Tern terminal.
- `skills/{teamloom,pm-scrum,dynamic-teamwork}` — Portable `SKILL.md` packages for AI Engineer CLIs.
- `docs/{SPEC.md,FORMAL-PROOFS.md}` — Constitutional specification and formal proof matrix.
- `CONTRIBUTING.md` & `AGENTS.md` — 3-Stage Verus Formal-First & [Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html) collaboration contracts.

## Development Toolchain & Engineering Standards

`teamloom` follows a strict **3-Stage Verus Formal-First** workflow (`Prove -> Code -> Formal-Derived Tests`) and the **[Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html)** (`100% Safe Rust`, `unsafe_code = "forbid"`, `max_width = 100`, `clippy -D warnings`). See [`CONTRIBUTING.md`](CONTRIBUTING.md) and [`AGENTS.md`](AGENTS.md) for full contributor and AI-agent rules.

Bootstrap the pinned Rust (`1.100.0`), Verus (`0.2026.11.22.1ce6a59`), `vstd` (`=0.0.0-2026-11-22-0344`), and Z3 (`4.16.0`) toolchain ([`rust-toolchain.toml`](rust-toolchain.toml)):

```sh
./scripts/bootstrap-dev-tools.sh
```

Run the canonical Cargo verification aliases defined in [`.cargo/config.toml`](.cargo/config.toml):

```sh
# 1. Google Rust Style formatting check (max_width = 100)
cargo fmt-check

# 2. Machine-check Verus formal proofs (--locked --check-toolchain --no-cheating)
cargo verify-formal

# 3. Strict Clippy lints (--workspace --all-targets --locked -- -D warnings)
cargo lint

# 4. Run unit, formal-conformance, 200-trace oracle, HTTP E2E, and zero-leak tests
cargo test-all
```

## Quick Start

```sh
export TEAMLOOM_OPERATOR_TOKEN="$(openssl rand -hex 24)"

# Register PM-Header, PM-Pair, Builder, and Independent Reviewers
cargo run -p teamloom-cli -- swarm upsert --team pm-header-main --role pm-header --host workstation --client agy
cargo run -p teamloom-cli -- swarm upsert --team pm-pair-judge --role pm-pair --host worker-01 --client claude
cargo run -p teamloom-cli -- swarm upsert --team builder-core --role builder --host worker-01 --client claude

# Start the control plane & read-only cockpit on 127.0.0.1:47492
cargo run -p teamloom-cli -- server --bind 127.0.0.1:47492
```

## License

MIT — see [LICENSE](LICENSE).
