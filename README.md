# teamloom

TeamLoom coordinates coding agents across hosts. Use the CLI to assign work,
exchange durable messages, review patches and reconcile repository outcomes.
Use the board to follow progress.

- [Plan and run a dependency graph](docs/PLANNING.md) for Codex, Codex Test, Claude and AgY.
- [Configure optional Tern wakeups](docs/WAKE-RELAY.md) while keeping the inbox durable.
- [Set up reviews, merge recovery and a read-only board](docs/SPEC.md).
- [Inspect verified state transitions](docs/FORMAL-PROOFS.md). The proof boundary
  excludes SQLite, Git, transport, terminals and external client behavior.
- [Check a release](docs/RELEASE-CHECKS.md) or [see the roadmap](docs/ROADMAP.md).

## Workspace Layout

- `crates/teamloom-formal` — Verus-verified state machines (`circuit`, `seat_handoff`, `a2a_guard`, `symphony`, `kanban_cas`, `durable`, `journal`).
- `crates/teamloom-symphony` — `WORKFLOW.md` loader, Symphony scheduler, and CAS Scrum Kanban engine.
- `crates/teamloom-core` — SQLite WAL durable ledger, secret/injection guards, multi-host CLI daemon runtime, and Rust SDK.
- `crates/teamloom-server` — Authenticated Axum HTTP server and 12-hex browser-paired `/board` cockpit.
- `crates/teamloom-cli` — `teamloom` single-binary CLI.
- `plugins/tern-teamloom` — Native `--!strict` Luau cockpit block for the Tern terminal.
- `skills/{teamloom,pm-scrum,dynamic-teamwork}` — Portable `SKILL.md` packages for AI Engineer CLIs.
- [Optional Tern wake relay](docs/WAKE-RELAY.md) — configure trusted local or SSH routes for pending A2A notices and bounded stream recovery.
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

# Register a header, pair and builder in a new private workspace
cargo run -p teamloom-cli -- swarm upsert --team pm-header-main --role pm-header --host workstation --client agy
cargo run -p teamloom-cli -- swarm upsert --team pm-pair-judge --role pm-pair --host worker-01 --client claude
cargo run -p teamloom-cli -- swarm upsert --team builder-core --role builder --host worker-01 --client claude

# Start the control plane & read-only cockpit on 127.0.0.1:47492
cargo run -p teamloom-cli -- server --bind 127.0.0.1:47492
```

## License

MIT — see [LICENSE](LICENSE).
