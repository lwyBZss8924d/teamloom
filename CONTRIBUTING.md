# Contributing to TeamLoom

Thank you for contributing to **teamloom**—whether you are a human software engineer or an autonomous AI Engineer (`codex`, `claude`, `agy`) iterating on your own team orchestration harness.

All changes to `teamloom` follow two non-negotiable engineering pillars:

1. **Verus Formal-First 3-Stage Discipline** (`Prove -> Code -> Formal-Derived Tests`)
2. **[Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html)** (`100% Safe Rust`, `max_width = 100`, `clippy -D warnings`)

---

## 1. Pinned Rust & Verus Development Toolchain

`teamloom` pins its Rust compiler, Verus verifier, `vstd` standard library, and Z3 SMT solver together so formal verification and native compilation are 100% reproducible across macOS (`arm64` / `x86_64`) and Linux (`x86_64`):

| Tool / Crate | Pinned Version | Configuration File |
|---|---|---|
| Rust Toolchain | `1.100.0` (`rustfmt`, `clippy`, `rust-src`, `rustc-dev`, `llvm-tools-preview`) | [`rust-toolchain.toml`](rust-toolchain.toml) |
| Crate MSRV | `1.96` | [`Cargo.toml`](Cargo.toml), [`clippy.toml`](clippy.toml) |
| Verus Verifier | `0.2026.11.22.1ce6a59` | [`Cargo.toml`](Cargo.toml) `[workspace.metadata.verus]` |
| `vstd` | `=0.0.0-2026-11-22-0344` | [`crates/teamloom-formal/Cargo.toml`](crates/teamloom-formal/Cargo.toml) |
| Z3 SMT Solver | `4.16.0` (bundled with Verus release) | [`scripts/bootstrap-dev-tools.sh`](scripts/bootstrap-dev-tools.sh) |

Bootstrap all required development tools with one command:

```sh
./scripts/bootstrap-dev-tools.sh
```

---

## 2. Mandatory 3-Stage Formal-First Engineering Workflow

Every change that introduces or modifies governance rules, PR circuit transitions, seat handoffs, Duplex A2A envelope/guard rules, Symphony scheduling/leases, Kanban CAS transitions, or durable signal/journal state **must** follow this strict three-stage order:

### Stage 1: Formal Specification & Verus Proof First (`crates/teamloom-formal`)

Before writing or modifying production code in `teamloom-symphony`, `teamloom-core`, `teamloom-server`, or `teamloom-cli`:

1. Express the state transition, input domain, error variants, invariants, and postconditions (`ensures`) inside [`crates/teamloom-formal`](crates/teamloom-formal/src/lib.rs).
2. **Total Exported Functions (`Zero requires`)**: Exported `pub fn` entrypoints in `teamloom-formal` must have **zero `requires` clauses**. Unverified Rust callers outside `verus! { ... }` are not checked against `requires`; validate every boundary condition explicitly in code and return typed `Result` / error enum variants.
3. **Zero Proof Escapes**: Never use `admit()`, `assume(...)`, `#[verifier::external_body]`, or `#[verifier:: assume_specification]` shortcuts. Always pass `-- --no-cheating`.
4. **Non-Vacuity & Mutation Checks**:
   - Include or update a concrete reachability witness (`witness_*`) proving that every target state (`Ok(...)`) is genuinely reachable under the stated `ensures`.
   - Temporarily mutate the new guard in the `exec` body and confirm `cargo verify-focus` rejects the broken code (`exit = 101`), then restore the guard.

Verify Stage 1 with:

```sh
cargo verify-formal
```

### Stage 2: Production Rust Implementation ([Google Rust Style Guide](https://google.github.io/styleguide/rustguide.html))

Implement the production storage, runtime, HTTP, or CLI wiring by calling the verified `teamloom-formal` transition functions directly (never duplicating rule logic in unverified `if`/`match` branches):

- **Formatting**: 4-space indentation, `max_width = 100` ([`rustfmt.toml`](rustfmt.toml)), Unix LF newlines. Run `cargo fmt --all`.
- **Memory & Type Safety**: `unsafe_code = "forbid"` workspace-wide. Prefer strong domain structs/enums over raw booleans or untyped maps.
- **Naming & Documentation**: Follow idiomatic Rust / Google Rust Style naming (`UpperCamelCase` types/traits/variants, `snake_case` functions/modules/fields, `SCREAMING_SNAKE_CASE` constants) and write concise `///` rustdoc comments on every `pub` item.
- **Error Handling**: Use structured `thiserror::Error` enums ([`TeamLoomError`](crates/teamloom-core/src/error.rs)). Never use `.unwrap()`, `todo!()`, `unimplemented!()`, or `dbg!()` in production library/server/CLI paths.
- **Simplicity & Minimal Dependencies**: Keep changes surgical; do not add speculative abstractions or unnecessary external crates.

Verify Stage 2 with:

```sh
cargo fmt-check
cargo lint
```

### Stage 3: Formal-Derived Unit, Property & Crash-Recovery Regression Tests

Translate each formal postcondition, refusal branch, and crash/recovery boundary into deterministic Rust tests:

- Directed conformance & negative tests in [`crates/teamloom-core/tests/formal_conformance.rs`](crates/teamloom-core/tests/formal_conformance.rs).
- Randomized multi-step history checks against an independent reference oracle (`random_history_reference_oracle_fuzz_*`).
- End-to-end authenticated HTTP, Symphony, Kanban CAS, and `/board` pairing tests in [`crates/teamloom-server/tests/http_and_symphony_e2e.rs`](crates/teamloom-server/tests/http_and_symphony_e2e.rs).
- Open-source hygiene check in [`crates/teamloom-core/tests/hygiene_zero_leak.rs`](crates/teamloom-core/tests/hygiene_zero_leak.rs).

Verify Stage 3 with:

```sh
cargo test-all
```

---

## 3. Open-Source Hygiene & Security Rules

- Never commit private workstation hostnames, internal LAN IPs, local volume paths, personal emails, session UUIDs, API keys, `.env` files, or secret manager URIs (`op://...`).
- Keep examples and tests 100% self-contained using generic identifiers (`workstation`, `worker-01`, `example-project`).

---

## 4. Pre-PR Verification Checklist

Every pull request must pass all four checks locally and in [GitHub Actions CI](.github/workflows/ci.yml):

```sh
cargo fmt-check
cargo verify-formal
cargo lint
cargo test-all
```
