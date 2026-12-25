## Summary

- Describe the capability, bug fix, or formal law refinement.

## 3-Stage Formal-First & Google Rust Style Checklist

- [ ] **Stage 1 (Verus Formal Proof First)**: Updated specifications/invariants in `crates/teamloom-formal` (total `requires`-free `pub fn`, non-vacuity witness, negative mutation check) and verified `cargo verify-formal` passes with `0 errors` under `--no-cheating`.
- [ ] **Stage 2 (Google Rust Style Guide)**: Adheres to <https://google.github.io/styleguide/rustguide.html> (`max_width = 100`, `unsafe_code = "forbid"`, `///` rustdocs on `pub` items, structured errors, zero production `.unwrap()`); `cargo fmt-check` and `cargo lint` pass with zero warnings.
- [ ] **Stage 3 (Formal-Derived Regression & Zero-Leak Tests)**: Added/updated conformance, crash-recovery, or property tests derived from the formal contract; `cargo test-all` passes including `hygiene_zero_leak`.
