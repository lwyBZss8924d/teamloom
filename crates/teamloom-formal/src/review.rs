//! T2/T3. The SQL layer binds each full report digest to one exact tuple and loads
//! the latest judgment of each gate for the selected change and verbatim patch.

use crate::circuit::{CircuitError, CircuitState, CircuitStatus, GateVerdict};
use vstd::prelude::*;

verus! {

/// A replay returns current state, a conflict changes nothing.
#[derive(Structural, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewDisposition {
    Apply,
    Replay,
    Conflict,
    MissingReport,
}

/// A digest may not be rebound to a different change, patch, gate, reviewer or decision.
/// A legacy approval or a reset may never erase an outstanding objection.
pub fn classify_review(
    known_binding_matches: Option<bool>,
    has_report: bool,
    prior: GateVerdict,
    same_reviewer: bool,
    round_charged: bool,
    proposed: GateVerdict,
) -> (d: ReviewDisposition)
    ensures
        known_binding_matches == Some(true) ==> d == ReviewDisposition::Replay,
        known_binding_matches == Some(false) ==> d == ReviewDisposition::Conflict,
        d == ReviewDisposition::Apply ==> known_binding_matches is None,
        (known_binding_matches is None && prior == GateVerdict::Hold && same_reviewer
            && (proposed == GateVerdict::Pending || (!has_report && proposed == GateVerdict::Pass)))
            ==> d == ReviewDisposition::MissingReport,
        (known_binding_matches is None && prior == GateVerdict::Hold && same_reviewer
            && !has_report && round_charged && proposed == GateVerdict::Hold)
            ==> d == ReviewDisposition::Replay,
        (known_binding_matches is None && has_report && proposed != GateVerdict::Pending)
            ==> d == ReviewDisposition::Apply,
        (known_binding_matches is None && prior != GateVerdict::Hold)
            ==> d == ReviewDisposition::Apply,
{
    if let Some(matches) = known_binding_matches {
        return if matches { ReviewDisposition::Replay } else { ReviewDisposition::Conflict };
    }
    if prior == GateVerdict::Hold && same_reviewer {
        if proposed == GateVerdict::Pending || (!has_report && proposed == GateVerdict::Pass) {
            return ReviewDisposition::MissingReport;
        }
        if !has_report && round_charged && proposed == GateVerdict::Hold {
            return ReviewDisposition::Replay;
        }
    }
    ReviewDisposition::Apply
}

/// Latest recorded decision on the exact patch, or an empty gate.
#[derive(Structural, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchGate {
    pub team: Option<u32>,
    pub verdict: GateVerdict,
    pub identified: bool,
}

/// Only an identified PASS can follow the patch across replacement. A legacy HOLD
/// remains binding, but its first fresh objection in the new round counts as before.
pub fn effective_gate(team: u32, verdict: GateVerdict, identified: bool) -> (gate: PatchGate)
    ensures
        verdict == GateVerdict::Hold ==> gate.team == Some(team) && gate.verdict == verdict,
        (verdict == GateVerdict::Pass && identified)
            ==> gate.team == Some(team) && gate.verdict == verdict,
        (verdict == GateVerdict::Pending || (verdict == GateVerdict::Pass && !identified))
            ==> gate.team is None && gate.verdict == GateVerdict::Pending,
        gate.identified == identified,
{
    if verdict == GateVerdict::Hold || (verdict == GateVerdict::Pass && identified) {
        PatchGate { team: Some(team), verdict, identified }
    } else {
        PatchGate { team: None, verdict: GateVerdict::Pending, identified }
    }
}

/// Project the gate history immediately after a changed-patch sync. Restoring
/// two objections costs exactly one round. No review is re-filed.
pub fn restore_patch_reviews(
    fresh: CircuitState,
    verifier: PatchGate,
    delivery: PatchGate,
) -> (out: Result<CircuitState, CircuitError>)
    ensures
        out is Ok ==> (
            out->Ok_0.verifier_team == verifier.team
            && out->Ok_0.verifier_verdict == verifier.verdict
            && out->Ok_0.delivery_team == delivery.team
            && out->Ok_0.delivery_verdict == delivery.verdict
            && out->Ok_0.head_id == fresh.head_id && out->Ok_0.patch_id == fresh.patch_id
            && out->Ok_0.ci_state == fresh.ci_state
            && out->Ok_0.judge_grants_used == fresh.judge_grants_used
            && out->Ok_0.max_judge_grants == fresh.max_judge_grants
            && out->Ok_0.max_objections == fresh.max_objections
            && out->Ok_0.round_has_objection == (fresh.round_has_objection
                || (verifier.identified && verifier.verdict == GateVerdict::Hold)
                || (delivery.identified && delivery.verdict == GateVerdict::Hold))
            && (out->Ok_0.round_has_objection && !fresh.round_has_objection
                ==> out->Ok_0.objection_count == fresh.objection_count + 1)
            && (out->Ok_0.round_has_objection == fresh.round_has_objection
                ==> out->Ok_0.objection_count == fresh.objection_count)
            && (fresh.status == CircuitStatus::TrippedGateLoop
                ==> out->Ok_0.status == CircuitStatus::TrippedGateLoop)
            && (out->Ok_0.objection_count > fresh.max_objections
                && fresh.override_objection_granted != Some(out->Ok_0.objection_count)
                ==> out->Ok_0.status == CircuitStatus::TrippedGateLoop)
        ),
        (fresh.status != CircuitStatus::Merged && fresh.status != CircuitStatus::Abandoned
            && fresh.objection_count < u32::MAX) ==> out is Ok,
{
    if fresh.status == CircuitStatus::Merged || fresh.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    let charged = fresh.round_has_objection
        || (verifier.identified && verifier.verdict == GateVerdict::Hold)
        || (delivery.identified && delivery.verdict == GateVerdict::Hold);
    let count = if charged && !fresh.round_has_objection {
        match fresh.objection_count.checked_add(1) {
            Some(n) => n,
            None => return Err(CircuitError::CounterOverflow),
        }
    } else {
        fresh.objection_count
    };
    let status = if fresh.status == CircuitStatus::TrippedGateLoop
        || (count > fresh.max_objections && fresh.override_objection_granted != Some(count)) {
        CircuitStatus::TrippedGateLoop
    } else if count > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };
    Ok(CircuitState {
        verifier_team: verifier.team, verifier_verdict: verifier.verdict,
        delivery_team: delivery.team, delivery_verdict: delivery.verdict,
        round_has_objection: charged, objection_count: count, status, ..fresh
    })
}

#[cfg(verus_only)]
fn witness_report_and_returning_objection() {
    let pass = GateVerdict::Pass;
    let hold = GateVerdict::Hold;
    let old = classify_review(Some(true), true, hold, true, true, pass);
    let new = classify_review(None, true, hold, true, true, pass);
    let missing = classify_review(None, false, hold, true, true, pass);
    let gate = effective_gate(12, hold, true);
    assert(old == ReviewDisposition::Replay && new == ReviewDisposition::Apply);
    assert(missing == ReviewDisposition::MissingReport);
    assert(gate.team == Some(12) && gate.verdict == hold);
    let fresh = CircuitState {
        head_id: 4, base_id: 1, patch_id: 2, owner_team: 7, objection_count: 1,
        round_has_objection: false, max_objections: 1, judge_grants_used: 0,
        max_judge_grants: 2, status: CircuitStatus::Remediating,
        ci_state: crate::circuit::CiState::Pending, verifier_team: None,
        verifier_verdict: GateVerdict::Pending, delivery_team: None,
        delivery_verdict: GateVerdict::Pending, override_objection_granted: None,
        residual_accepted_patch_id: None, merge_commit_id: None, merge_conformity: None
    };
    let other = effective_gate(13, hold, true);
    let restored = restore_patch_reviews(fresh, gate, other);
    assert(restored is Ok && restored->Ok_0.objection_count == 2
        && restored->Ok_0.status == CircuitStatus::TrippedGateLoop);

}

} // verus!
