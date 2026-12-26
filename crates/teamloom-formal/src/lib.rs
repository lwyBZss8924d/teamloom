//! Verus-verified formal state-machine kernel for `teamloom`.
//!
//! Every core governance, concurrency, messaging, Kanban, Symphony, and durable-execution
//! state transition in `teamloom` is specified and mathematically proved here first under
//! `cargo verus verify -p teamloom-formal -- --no-cheating`, with total (`requires`-free)
//! exported functions called directly by `teamloom-symphony`, `teamloom-core`, and
//! `teamloom-server`.

pub mod a2a_guard;
pub mod circuit;
pub mod durable;
pub mod journal;
pub mod kanban_cas;
pub mod pair_pact;
pub mod permit;
pub mod planning;
pub mod repository;
pub mod resources;
pub mod review;
pub mod seat_handoff;
pub mod symphony;
pub mod wake;
