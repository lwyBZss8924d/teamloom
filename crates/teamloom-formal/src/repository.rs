//! Total guards for registration, authenticated reviews and repository observations.

use crate::circuit::{ActorRole, CiState, CircuitState, GateVerdict};
use vstd::prelude::*;

verus! {

/// Only an actual operator or current header can assign an independent author.
pub fn can_register(
    role: ActorRole, actor: u32, header: u32, author: u32, author_role: ActorRole,
) -> (ok: bool)
    ensures
        ok == (header != 0 && header != author && author_role == ActorRole::Builder
            && (role == ActorRole::Operator || (role == ActorRole::PmHeader && actor == header))),
{
    header != 0 && header != author && author_role == ActorRole::Builder
        && (role == ActorRole::Operator || (role == ActorRole::PmHeader && actor == header))
}

/// An adapter credential replaces, rather than supplements, the legacy operator reporting route.
pub fn repository_authorized(configured: bool, matches_adapter: bool, operator: bool) -> (ok: bool)
    ensures
        ok == (if configured { matches_adapter } else { operator }),
{
    if configured { matches_adapter } else { operator }
}

/// Administrative authority does not include the right to sign a team's message or verdict.
pub fn is_own_seat(operator: bool, same_team: bool) -> (ok: bool)
    ensures
        ok == (!operator && same_team),
{
    !operator && same_team
}

/// Preserve a previous reviewer's right to withdraw an approval after changing roles.
pub fn may_review(
    credential_role: ActorRole, delivery: bool, prior_reviewer: bool, verdict: GateVerdict,
    assigned: Option<u32>, actor: u32,
) -> (ok: bool)
    ensures
        ok == ((assigned is None || assigned == Some(actor))
            && ((verdict == GateVerdict::Hold && prior_reviewer)
              || credential_role == (if delivery { ActorRole::DeliveryReviewer } else { ActorRole::PrVerifier }))),
{
    if let Some(team) = assigned {
        if team != actor { return false; }
    }
    (verdict == GateVerdict::Hold && prior_reviewer)
        || credential_role == (if delivery { ActorRole::DeliveryReviewer } else { ActorRole::PrVerifier })
}

/// Both assignments must have independent, live review roles at the time of permission.
pub fn roles_current(verifier: ActorRole, delivery: ActorRole) -> (ok: bool)
    ensures
        ok == (verifier == ActorRole::PrVerifier && delivery == ActorRole::DeliveryReviewer),
{
    verifier == ActorRole::PrVerifier && delivery == ActorRole::DeliveryReviewer
}

/// A registration row or an old database has no trusted review or CI provenance by itself.
pub fn first_sync(state: CircuitState) -> (next: CircuitState)
    ensures
        next.ci_state == CiState::Pending,
        next.verifier_verdict != GateVerdict::Pass,
        next.delivery_verdict != GateVerdict::Pass,
        next.residual_accepted_patch_id is None,
        next.status == state.status,
        next.objection_count == state.objection_count,
        next.round_has_objection == state.round_has_objection,
        state.verifier_verdict == GateVerdict::Hold ==> next.verifier_verdict == GateVerdict::Hold,
        state.delivery_verdict == GateVerdict::Hold ==> next.delivery_verdict == GateVerdict::Hold,
{
    let mut state = state;
    state.ci_state = CiState::Pending;
    state.residual_accepted_patch_id = None;
    if state.verifier_verdict == GateVerdict::Pass {
        state.verifier_verdict = GateVerdict::Pending;
        state.verifier_team = None;
    }
    if state.delivery_verdict == GateVerdict::Pass {
        state.delivery_verdict = GateVerdict::Pending;
        state.delivery_team = None;
    }
    state
}

/// A head must match the full last synchronized tuple before any gate counts.
pub fn evidence_current(head: bool, base: bool, patch: bool) -> (ok: bool)
    ensures
        ok == (head && base && patch),
{
    head && base && patch
}

/// Legacy circuits without a target observation still require their own trusted PR sync.
/// Once the repository reports a tip, the PR's tested base must match it exactly.
pub fn target_matches(observed: bool, same_base: bool) -> (ok: bool)
    ensures
        ok == (!observed || same_base),
{
    !observed || same_base
}

/// The optional repository-host status fails on an outstanding HOLD or tripped circuit.
pub fn publication_fails(tripped: bool, verifier_hold: bool, waived: bool, delivery_hold: bool) -> (fail: bool)
    ensures
        fail == (tripped || (verifier_hold && !waived) || delivery_hold),
{
    tripped || (verifier_hold && !waived) || delivery_hold
}

/// A supplied identity is checked even outside strict session mode.
pub fn session_matches(required: bool, supplied: bool, registered_match: bool) -> (ok: bool)
    ensures
        ok == ((supplied && registered_match) || (!supplied && !required)),
{
    if supplied { registered_match } else { !required }
}

/// Non-vacuity witnesses include a valid registration, both credential routes, and a late HOLD.
pub fn witness_repository_inputs() -> (ok: bool)
    ensures
        ok,
{
    session_matches(true, true, true) && !session_matches(true, false, true)
        && !session_matches(true, true, false) && !session_matches(false, true, false)
        && can_register(ActorRole::PmHeader, 1, 1, 2, ActorRole::Builder)
        && !can_register(ActorRole::PrVerifier, 3, 1, 2, ActorRole::Builder)
        && repository_authorized(true, true, false) && repository_authorized(false, false, true)
        && !repository_authorized(true, false, true)
        && is_own_seat(false, true) && !is_own_seat(true, true)
        && may_review(ActorRole::PrVerifier, false, false, GateVerdict::Pass, Some(3), 3)
        && may_review(ActorRole::Builder, false, true, GateVerdict::Hold, Some(3), 3)
        && !may_review(ActorRole::Builder, false, true, GateVerdict::Pass, Some(3), 3)
        && roles_current(ActorRole::PrVerifier, ActorRole::DeliveryReviewer)
        && evidence_current(true, true, true) && !evidence_current(false, true, true)
        && target_matches(false, false) && target_matches(true, true)
        && !target_matches(true, false)
        && publication_fails(false, true, false, false)
        && !publication_fails(false, true, true, false)
}
} // verus!
