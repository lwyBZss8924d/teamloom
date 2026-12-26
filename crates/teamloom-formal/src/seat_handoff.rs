//! Formally verified PM Seat Exclusivity, Per-Seat Credential Binding, Monotonic Fencing Epochs,
//! Emergency Deadlock-Free Handoff Authority, and Quota-Aware Routing (`T7`, `C16`, `C18`, `N3`, `N4`, `I4`, `I5`).
//!
//! Every exported function in this module has a **total** input domain (`requires`-free).

use crate::circuit::ActorRole;
use vstd::prelude::*;

verus! {

/// Lifecycle state of a registered daemon seat.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SeatState {
    Active,
    Idle,
    Working,
    Paused,
    QuotaCooldown,
    Offline,
    Retired,
}

/// Reviewer route selected under `LAW-02` when primary or fallback runtimes face quota cooldowns.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum ReviewerRoute {
    Primary,
    ClaudeFallback,
    AgyFallback,
}

/// Refusal reasons for seat authentication, registration, role handoff, and fenced operations.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SeatError {
    UnauthenticatedSeat,
    SeatIdentitySpoof,
    SecondActivePmHeader,
    SecondActivePmPair,
    StaleLeaderEpoch,
    UnauthorizedHandoffInitiator,
    TargetHoldsExclusivePmRole,
    TargetInQuotaCooldown,
    UnparseableOrMissingCooldownEnd,
    SourceDoesNotHoldRole,
    EpochOverflow,
}

/// A pinned mutation is valid only in its exact leadership epoch, never a future epoch.
pub fn check_mutation_epoch(
    expected: u64,
    current: u64,
) -> (res: Result<(), SeatError>)
    ensures
        (expected == current) ==> res == Ok(()),
        (expected != current) ==> res == Err(SeatError::StaleLeaderEpoch),
{
    if expected != current {
        Err(SeatError::StaleLeaderEpoch)
    } else {
        Ok(())
    }
}

/// Non-vacuity witness: a handoff invalidates the old pin and enables the new one.
pub fn witness_mutation_epoch() -> (ok: bool)
    ensures
        ok,
{
    check_mutation_epoch(1, 1).is_ok()
        && check_mutation_epoch(1, 2).is_err()
        && check_mutation_epoch(2, 2).is_ok()
        && check_mutation_epoch(3, 2).is_err()
}

/// Snapshot of a seat's role, runtime state, fencing epoch, and quota cooldown timestamp.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct SeatSnapshot {
    pub team_id: u32,
    pub role: ActorRole,
    pub state: SeatState,
    pub quota_until_ms: Option<u64>,
    pub quota_parse_failed: bool,
    pub epoch: u64,
}

/// Verify per-seat credential binding (`T5`, `T6`, `T7` proof hygiene):
/// A bearer token bound to seat `S` can act ONLY as `claimed_team == S` (never as another team
/// and never as human `Operator`); only an explicit operator credential may claim `ActorRole::Operator`.
pub fn verify_seat_credential(
    credential_bound_seat: Option<u32>,
    is_operator_credential: bool,
    claimed_team: u32,
    claimed_role: ActorRole,
) -> (res: Result<(), SeatError>)
    ensures
        (!is_operator_credential && credential_bound_seat is None)
            ==> res == Err(SeatError::UnauthenticatedSeat),
        (!is_operator_credential
            && credential_bound_seat is Some
            && claimed_role == ActorRole::Operator)
            ==> res == Err(SeatError::SeatIdentitySpoof),
        (!is_operator_credential
            && credential_bound_seat is Some
            && credential_bound_seat->Some_0 != claimed_team)
            ==> res == Err(SeatError::SeatIdentitySpoof),
        res is Ok ==> (
            is_operator_credential
            || (credential_bound_seat == Some(claimed_team) && claimed_role != ActorRole::Operator)
        ),
{
    if is_operator_credential {
        return Ok(());
    }
    match credential_bound_seat {
        None => Err(SeatError::UnauthenticatedSeat),
        Some(bound_team) => {
            if claimed_role == ActorRole::Operator || bound_team != claimed_team {
                Err(SeatError::SeatIdentitySpoof)
            } else {
                Ok(())
            }
        }
    }
}

/// Normalize `QuotaCooldown` automatically to `Idle` once `now_ms >= quota_until_ms` (`C18`).
pub fn effective_seat_state(
    state: SeatState,
    quota_until_ms: Option<u64>,
    quota_parse_failed: bool,
    now_ms: u64,
) -> (eff: SeatState)
    ensures
        (state == SeatState::QuotaCooldown
            && !quota_parse_failed
            && quota_until_ms is Some
            && now_ms >= quota_until_ms->Some_0)
            ==> eff == SeatState::Idle,
        (state == SeatState::QuotaCooldown
            && (quota_parse_failed || quota_until_ms is None || now_ms < quota_until_ms->Some_0))
            ==> eff == SeatState::QuotaCooldown,
        state != SeatState::QuotaCooldown ==> eff == state,
{
    if state == SeatState::QuotaCooldown {
        if !quota_parse_failed {
            if let Some(until) = quota_until_ms {
                if now_ms >= until {
                    return SeatState::Idle;
                }
            }
        }
        SeatState::QuotaCooldown
    } else {
        state
    }
}

/// Spec predicate: seat is currently blocked by an active or unparseable quota cooldown (`N4`).
pub open spec fn is_quota_blocked_spec(
    state: SeatState,
    quota_until_ms: Option<u64>,
    quota_parse_failed: bool,
    now_ms: u64,
) -> bool {
    quota_parse_failed
        || (state == SeatState::QuotaCooldown
            && (quota_until_ms is None || now_ms < quota_until_ms->Some_0))
}

/// Spec predicate: seat is currently unavailable (quota-blocked, paused, offline, or retired),
/// enabling the peer PM seat to initiate an emergency handoff to a third seat (`C16`, `T12`).
pub open spec fn is_seat_unavailable_spec(snap: SeatSnapshot, now_ms: u64) -> bool {
    is_quota_blocked_spec(snap.state, snap.quota_until_ms, snap.quota_parse_failed, now_ms)
        || snap.state == SeatState::Paused
        || snap.state == SeatState::Offline
        || snap.state == SeatState::Retired
}

fn is_quota_blocked_exec(
    state: SeatState,
    quota_until_ms: Option<u64>,
    quota_parse_failed: bool,
    now_ms: u64,
) -> (blocked: bool)
    ensures
        blocked == is_quota_blocked_spec(state, quota_until_ms, quota_parse_failed, now_ms),
{
    if quota_parse_failed {
        return true;
    }
    let eff = effective_seat_state(state, quota_until_ms, false, now_ms);
    eff == SeatState::QuotaCooldown
}

fn is_seat_unavailable_exec(snap: SeatSnapshot, now_ms: u64) -> (unavail: bool)
    ensures
        unavail == is_seat_unavailable_spec(snap, now_ms),
{
    is_quota_blocked_exec(snap.state, snap.quota_until_ms, snap.quota_parse_failed, now_ms)
        || snap.state == SeatState::Paused
        || snap.state == SeatState::Offline
        || snap.state == SeatState::Retired
}

/// Spec predicate: initiator is authorized to start a PM role handoff (`from -> to`).
pub open spec fn is_authorized_handoff_initiator_spec(
    handoff_is_header: bool,
    initiator_team: u32,
    initiator_role: ActorRole,
    from: SeatSnapshot,
    to: SeatSnapshot,
    now_ms: u64,
) -> bool {
    let peer_role = if handoff_is_header { ActorRole::PmPair } else { ActorRole::PmHeader };
    initiator_role == ActorRole::Operator
        || initiator_team == from.team_id
        || (initiator_role == peer_role
            && initiator_team != to.team_id
            && is_seat_unavailable_spec(from, now_ms))
}

/// Validate registration or update of a seat against active `pm-header`/`pm-pair` exclusivity
/// and monotonic fencing epoch (`C16a`, `C16b`, `T7`).
pub fn validate_seat_upsert(
    active_pm_header: Option<u32>,
    active_pm_pair: Option<u32>,
    current_leader_epoch: u64,
    candidate_team: u32,
    candidate_role: ActorRole,
    candidate_active: bool,
    candidate_epoch: u64,
) -> (res: Result<u64, SeatError>)
    ensures
        (candidate_role == ActorRole::PmHeader
            && candidate_active
            && active_pm_header is Some
            && active_pm_header->Some_0 != candidate_team)
            ==> res == Err(SeatError::SecondActivePmHeader),
        (candidate_role == ActorRole::PmHeader
            && candidate_active
            && (active_pm_header is None || active_pm_header == Some(candidate_team))
            && candidate_epoch < current_leader_epoch)
            ==> res == Err(SeatError::StaleLeaderEpoch),
        (candidate_role == ActorRole::PmPair
            && candidate_active
            && active_pm_pair is Some
            && active_pm_pair->Some_0 != candidate_team)
            ==> res == Err(SeatError::SecondActivePmPair),
{
    if candidate_role == ActorRole::PmHeader && candidate_active {
        if let Some(cur) = active_pm_header {
            if cur != candidate_team {
                return Err(SeatError::SecondActivePmHeader);
            }
        }
        if candidate_epoch < current_leader_epoch {
            return Err(SeatError::StaleLeaderEpoch);
        }
    }
    if candidate_role == ActorRole::PmPair && candidate_active {
        if let Some(cur_pair) = active_pm_pair {
            if cur_pair != candidate_team {
                return Err(SeatError::SecondActivePmPair);
            }
        }
    }
    Ok(current_leader_epoch)
}

/// Verified outcome of an atomic `pm-header` or `pm-pair` handoff (`N3`, `N4`, `I4`, `I5`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct HandoffTransition {
    pub outgoing_new_role: ActorRole,
    pub outgoing_new_state: SeatState,
    pub incoming_new_role: ActorRole,
    pub incoming_new_state: SeatState,
    pub new_leader_epoch: u64,
}

/// Validate and compute an atomic role handoff (`pm-header` or `pm-pair`) with initiator check
/// and monotonic fencing epoch bump (`C16`, `N3`, `N4`, `I4`, `I5`, `T7`).
pub fn step_role_handoff(
    handoff_is_header: bool,
    initiator_team: u32,
    initiator_role: ActorRole,
    from: SeatSnapshot,
    to: SeatSnapshot,
    current_leader_epoch: u64,
    now_ms: u64,
) -> (res: Result<HandoffTransition, SeatError>)
    ensures
        !is_authorized_handoff_initiator_spec(
            handoff_is_header,
            initiator_team,
            initiator_role,
            from,
            to,
            now_ms,
        ) ==> res == Err(SeatError::UnauthorizedHandoffInitiator),
        (is_authorized_handoff_initiator_spec(
            handoff_is_header,
            initiator_team,
            initiator_role,
            from,
            to,
            now_ms,
        ) && from.role == (if handoff_is_header { ActorRole::PmHeader } else { ActorRole::PmPair })
            && (to.role == ActorRole::PmHeader || to.role == ActorRole::PmPair))
            ==> res == Err(SeatError::TargetHoldsExclusivePmRole),
        (is_authorized_handoff_initiator_spec(
            handoff_is_header,
            initiator_team,
            initiator_role,
            from,
            to,
            now_ms,
        ) && from.role == (if handoff_is_header { ActorRole::PmHeader } else { ActorRole::PmPair })
            && to.role != ActorRole::PmHeader
            && to.role != ActorRole::PmPair
            && is_quota_blocked_spec(to.state, to.quota_until_ms, to.quota_parse_failed, now_ms))
            ==> (res == Err(SeatError::UnparseableOrMissingCooldownEnd)
                || res == Err(SeatError::TargetInQuotaCooldown)),
        (is_authorized_handoff_initiator_spec(
            handoff_is_header,
            initiator_team,
            initiator_role,
            from,
            to,
            now_ms,
        ) && from.role == (if handoff_is_header { ActorRole::PmHeader } else { ActorRole::PmPair })
            && to.role != ActorRole::PmHeader
            && to.role != ActorRole::PmPair
            && !is_quota_blocked_spec(to.state, to.quota_until_ms, to.quota_parse_failed, now_ms)
            && !(to.state == SeatState::QuotaCooldown && to.quota_until_ms is None)
            && current_leader_epoch < u64::MAX)
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.new_leader_epoch == current_leader_epoch + 1
            && res->Ok_0.outgoing_new_role == ActorRole::HistoricalPm
            && res->Ok_0.outgoing_new_state == SeatState::Paused
            && res->Ok_0.incoming_new_state == SeatState::Active
        ),
{
    let peer_role = if handoff_is_header {
        ActorRole::PmPair
    } else {
        ActorRole::PmHeader
    };
    let from_unavail = is_seat_unavailable_exec(from, now_ms);
    let initiator_ok = initiator_role == ActorRole::Operator
        || initiator_team == from.team_id
        || (initiator_role == peer_role && initiator_team != to.team_id && from_unavail);
    if !initiator_ok {
        return Err(SeatError::UnauthorizedHandoffInitiator);
    }

    let expected_role = if handoff_is_header {
        ActorRole::PmHeader
    } else {
        ActorRole::PmPair
    };
    if from.role != expected_role {
        return Err(SeatError::SourceDoesNotHoldRole);
    }
    if to.role == ActorRole::PmHeader || to.role == ActorRole::PmPair {
        return Err(SeatError::TargetHoldsExclusivePmRole);
    }
    if to.quota_parse_failed || (to.state == SeatState::QuotaCooldown && to.quota_until_ms.is_none()) {
        return Err(SeatError::UnparseableOrMissingCooldownEnd);
    }
    if is_quota_blocked_exec(to.state, to.quota_until_ms, to.quota_parse_failed, now_ms) {
        return Err(SeatError::TargetInQuotaCooldown);
    }
    let next_epoch = match current_leader_epoch.checked_add(1) {
        Some(e) => e,
        None => return Err(SeatError::EpochOverflow),
    };
    Ok(HandoffTransition {
        outgoing_new_role: ActorRole::HistoricalPm,
        outgoing_new_state: SeatState::Paused,
        incoming_new_role: expected_role,
        incoming_new_state: SeatState::Active,
        new_leader_epoch: next_epoch,
    })
}

/// Quota-aware reviewer route selector (`LAW-02`): never selects a runtime currently in quota cooldown.
pub fn select_reviewer_route(
    primary_blocked: bool,
    claude_blocked: bool,
    agy_blocked: bool,
) -> (res: Result<ReviewerRoute, SeatError>)
    ensures
        !primary_blocked ==> res == Ok(ReviewerRoute::Primary),
        (primary_blocked && !claude_blocked) ==> res == Ok(ReviewerRoute::ClaudeFallback),
        (primary_blocked && claude_blocked && !agy_blocked) ==> res == Ok(ReviewerRoute::AgyFallback),
        (primary_blocked && claude_blocked && agy_blocked) ==> res == Err(SeatError::TargetInQuotaCooldown),
{
    if !primary_blocked {
        Ok(ReviewerRoute::Primary)
    } else if !claude_blocked {
        Ok(ReviewerRoute::ClaudeFallback)
    } else if !agy_blocked {
        Ok(ReviewerRoute::AgyFallback)
    } else {
        Err(SeatError::TargetInQuotaCooldown)
    }
}

/// Non-vacuity witness proving emergency `PmPair`-initiated handoff to a third seat when `PmHeader`
/// hits weekly quota, while refusing `PmPair` self-promotion.
pub fn witness_emergency_handoff_non_vacuous() -> (ok: bool)
    ensures
        ok,
{
    let exhausted_header = SeatSnapshot {
        team_id: 1,
        role: ActorRole::PmHeader,
        state: SeatState::QuotaCooldown,
        quota_until_ms: Some(2000),
        quota_parse_failed: false,
        epoch: 1,
    };
    let pair_seat = SeatSnapshot {
        team_id: 2,
        role: ActorRole::PmPair,
        state: SeatState::Active,
        quota_until_ms: None,
        quota_parse_failed: false,
        epoch: 1,
    };
    let fresh_candidate = SeatSnapshot {
        team_id: 3,
        role: ActorRole::Builder,
        state: SeatState::Idle,
        quota_until_ms: None,
        quota_parse_failed: false,
        epoch: 1,
    };
    if step_role_handoff(true, 2, ActorRole::PmPair, exhausted_header, pair_seat, 1, 1000).is_ok() {
        return false;
    }
    match step_role_handoff(true, 2, ActorRole::PmPair, exhausted_header, fresh_candidate, 1, 1000)
    {
        Ok(tr) => tr.new_leader_epoch == 2,
        Err(_) => false,
    }
}

} // verus!
