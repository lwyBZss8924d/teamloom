//! Single-flight authorization. Equality on full repository identities is checked at the
//! transaction boundary. A lost response is never a reason to execute a second time.
use vstd::prelude::*;

verus! {

/// Whether a request may perform a merge.
#[derive(Structural, Copy, Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Execute,
    InDoubt,
    Stale,
}

/// The caller must also pass the independent circuit checks in the same transaction.
pub fn decide(pending: bool, head_matches: bool, tip_matches: bool) -> (d: Decision)
    ensures
        (d == Decision::Execute) == (!pending && head_matches && tip_matches),
        (d == Decision::InDoubt) == pending,
{
    if pending { Decision::InDoubt }
    else if head_matches && tip_matches { Decision::Execute }
    else { Decision::Stale }
}

/// A queued or stale report may not unlock a pending permit.
pub fn release_after_failure(exact_attempt: bool, not_merged: bool) -> (ok: bool)
    ensures ok == (exact_attempt && not_merged),
{
    exact_attempt && not_merged
}

/// A repository fact still lands when no permit was issued, but cannot count as compliant.
pub fn conforms(exact_permit: bool, gates_passed: bool, current_base: bool) -> (ok: bool)
    ensures ok == (exact_permit && gates_passed && current_base),
{
    exact_permit && gates_passed && current_base
}

/// An unresolved attempt preserves the change.
pub fn may_abandon(owns_pending: bool) -> (ok: bool)
    ensures ok == !owns_pending,
{
    !owns_pending
}

/// Witness the grant, retry, failed attempt, recorded success and out-of-band paths.
pub fn witness_permit() -> (r: (Decision, Decision, bool, bool, bool, bool))
    ensures r == (Decision::Execute, Decision::InDoubt, true, true, false, false),
{
    (decide(false,true,true), decide(true,true,true),
     release_after_failure(true,true), conforms(true,true,true),
     conforms(false,true,true), may_abandon(true))
}

} // verus!
