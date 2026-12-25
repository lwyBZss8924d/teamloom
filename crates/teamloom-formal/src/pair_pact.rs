//! Formally verified Pair-PM Fast-Decision & Anti-Meta-Governance Pact (`LAW-05`).
//!
//! Prevents a paired PM control plane (`pm-header` + `pm-pair`) from turning single-PM
//! bottlenecks into multi-round bilateral meta-governance ping-pong loops:
//! 1. **Single-Exchange Ceiling (`exchanges <= 1`)**: Every bilateral plan/preflight/spec
//!    consultation settles in at most **one** response from `pm-pair`. Any attempt to open a
//!    second debate round returns `Err(PairPactError::MetaLoopForbidden)`.
//! 2. **Deterministic Single-Step Tie-Breaking**: Factual amendments backed by objective
//!    repository evidence (`has_repo_evidence == true`) take effect immediately (`AdoptedAmended`);
//!    subjective disagreements without repository counter-evidence settle immediately in the same
//!    exchange to `SmallerReversibleDefault` rather than spinning another round.
//! 3. **Bounded SLA Default-Go**: Once `now_ms >= deadline_ms`, `pm-header` settles an unanswered
//!    consultation via `DefaultGoSlaExpired` so background meta-review workflows never stall
//!    product delivery.
//! 4. **Product-First Non-Blocking Rule**: Internal harness backlog items never block product PR
//!    delivery unless an active security or data-loss blocker is flagged.
//!
//! Every exported function in this module has a **total** input domain (`requires`-free).

use crate::circuit::ActorRole;
use vstd::prelude::*;

verus! {

/// Lifecycle phase of a bounded bilateral PM consultation (`LAW-05`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum PairConsultationPhase {
    Proposed,
    Settled,
}

/// Single-pass response verdict submitted by `pm-pair`.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum PairVerdict {
    Approve,
    Amend,
    Disagree,
}

/// Deterministic terminal resolution of a settled Pair-PM consultation.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum PairResolution {
    ApprovedAsProposed,
    AdoptedRepoBackedAmendment,
    SmallerReversibleDefault,
    DefaultGoSlaExpired,
}

/// Refusal reasons enforcing `LAW-05` anti-meta-governance invariants.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum PairPactError {
    SameTeamCannotSelfPair,
    InvalidSlaWindow,
    DeadlineOverflow,
    UnauthorizedResponder,
    MetaLoopForbidden,
    SlaNotYetExpired,
}

/// Immutable snapshot of a bounded bilateral Pair-PM consultation.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct PairConsultationState {
    pub header_team: u32,
    pub pair_team: u32,
    pub phase: PairConsultationPhase,
    pub exchanges: u8,
    pub deadline_ms: u64,
    pub resolution: Option<PairResolution>,
}

/// Open invariant preserved across every reachable `PairConsultationState`:
/// distinct seats, `exchanges <= 1`, and `Settled <==> resolution.is_some()`.
pub open spec fn pair_pact_inv(s: PairConsultationState) -> bool {
    s.header_team != s.pair_team
        && s.exchanges <= 1
        && (s.phase == PairConsultationPhase::Proposed ==> (s.exchanges == 0 && s.resolution is None))
        && (s.phase == PairConsultationPhase::Settled ==> (s.exchanges <= 1 && s.resolution is Some))
}

/// Open a new bounded bilateral consultation between distinct `pm-header` and `pm-pair` seats.
pub fn open_pair_consultation(
    header_team: u32,
    pair_team: u32,
    now_ms: u64,
    sla_window_ms: u64,
) -> (res: Result<PairConsultationState, PairPactError>)
    ensures
        header_team == pair_team ==> res == Err(PairPactError::SameTeamCannotSelfPair),
        (header_team != pair_team && sla_window_ms == 0)
            ==> res == Err(PairPactError::InvalidSlaWindow),
        (header_team != pair_team && sla_window_ms > 0 && now_ms > u64::MAX - sla_window_ms)
            ==> res == Err(PairPactError::DeadlineOverflow),
        res is Ok ==> (
            pair_pact_inv(res->Ok_0)
            && res->Ok_0.phase == PairConsultationPhase::Proposed
            && res->Ok_0.exchanges == 0
            && res->Ok_0.deadline_ms == now_ms + sla_window_ms
        ),
{
    if header_team == pair_team {
        return Err(PairPactError::SameTeamCannotSelfPair);
    }
    if sla_window_ms == 0 {
        return Err(PairPactError::InvalidSlaWindow);
    }
    if now_ms > u64::MAX - sla_window_ms {
        return Err(PairPactError::DeadlineOverflow);
    }
    Ok(PairConsultationState {
        header_team,
        pair_team,
        phase: PairConsultationPhase::Proposed,
        exchanges: 0,
        deadline_ms: now_ms + sla_window_ms,
        resolution: None,
    })
}

/// Record `pm-pair`'s single-pass response and deterministically settle in 1 exchange (`LAW-05`).
pub fn respond_pair_consultation(
    state: PairConsultationState,
    actor_team: u32,
    actor_role: ActorRole,
    verdict: PairVerdict,
    has_repo_evidence: bool,
) -> (res: Result<PairConsultationState, PairPactError>)
    ensures
        state.header_team == state.pair_team ==> res == Err(PairPactError::SameTeamCannotSelfPair),
        (state.header_team != state.pair_team
            && (state.phase == PairConsultationPhase::Settled || state.exchanges >= 1))
            ==> res == Err(PairPactError::MetaLoopForbidden),
        (state.header_team != state.pair_team
            && state.phase == PairConsultationPhase::Proposed
            && state.exchanges == 0
            && (actor_role != ActorRole::PmPair || actor_team != state.pair_team))
            ==> res == Err(PairPactError::UnauthorizedResponder),
        res is Ok ==> (
            pair_pact_inv(res->Ok_0)
            && res->Ok_0.phase == PairConsultationPhase::Settled
            && res->Ok_0.exchanges == 1
            && (verdict == PairVerdict::Approve
                ==> res->Ok_0.resolution == Some(PairResolution::ApprovedAsProposed))
            && (verdict != PairVerdict::Approve && has_repo_evidence
                ==> res->Ok_0.resolution == Some(PairResolution::AdoptedRepoBackedAmendment))
            && (verdict != PairVerdict::Approve && !has_repo_evidence
                ==> res->Ok_0.resolution == Some(PairResolution::SmallerReversibleDefault))
        ),
{
    if state.header_team == state.pair_team {
        return Err(PairPactError::SameTeamCannotSelfPair);
    }
    if state.phase == PairConsultationPhase::Settled || state.exchanges >= 1 {
        return Err(PairPactError::MetaLoopForbidden);
    }
    if actor_role != ActorRole::PmPair || actor_team != state.pair_team {
        return Err(PairPactError::UnauthorizedResponder);
    }
    let resolution = match verdict {
        PairVerdict::Approve => PairResolution::ApprovedAsProposed,
        PairVerdict::Amend | PairVerdict::Disagree => {
            if has_repo_evidence {
                PairResolution::AdoptedRepoBackedAmendment
            } else {
                PairResolution::SmallerReversibleDefault
            }
        }
    };
    Ok(PairConsultationState {
        phase: PairConsultationPhase::Settled,
        exchanges: 1,
        resolution: Some(resolution),
        ..state
    })
}

/// Settle an unanswered consultation via `DefaultGoSlaExpired` once `now_ms >= state.deadline_ms`
/// so a long-running `pm-pair` meta-review can never stall product Swarm execution.
pub fn settle_pair_consultation_on_sla(
    state: PairConsultationState,
    actor_team: u32,
    actor_role: ActorRole,
    now_ms: u64,
) -> (res: Result<PairConsultationState, PairPactError>)
    ensures
        state.header_team == state.pair_team ==> res == Err(PairPactError::SameTeamCannotSelfPair),
        (state.header_team != state.pair_team
            && (state.phase == PairConsultationPhase::Settled || state.exchanges >= 1))
            ==> res == Err(PairPactError::MetaLoopForbidden),
        (state.header_team != state.pair_team
            && state.phase == PairConsultationPhase::Proposed
            && state.exchanges == 0
            && (actor_role != ActorRole::PmHeader || actor_team != state.header_team))
            ==> res == Err(PairPactError::UnauthorizedResponder),
        (state.header_team != state.pair_team
            && state.phase == PairConsultationPhase::Proposed
            && state.exchanges == 0
            && actor_role == ActorRole::PmHeader
            && actor_team == state.header_team
            && now_ms < state.deadline_ms)
            ==> res == Err(PairPactError::SlaNotYetExpired),
        res is Ok ==> (
            pair_pact_inv(res->Ok_0)
            && res->Ok_0.phase == PairConsultationPhase::Settled
            && res->Ok_0.exchanges == 0
            && res->Ok_0.resolution == Some(PairResolution::DefaultGoSlaExpired)
        ),
{
    if state.header_team == state.pair_team {
        return Err(PairPactError::SameTeamCannotSelfPair);
    }
    if state.phase == PairConsultationPhase::Settled || state.exchanges >= 1 {
        return Err(PairPactError::MetaLoopForbidden);
    }
    if actor_role != ActorRole::PmHeader || actor_team != state.header_team {
        return Err(PairPactError::UnauthorizedResponder);
    }
    if now_ms < state.deadline_ms {
        return Err(PairPactError::SlaNotYetExpired);
    }
    Ok(PairConsultationState {
        phase: PairConsultationPhase::Settled,
        exchanges: 0,
        resolution: Some(PairResolution::DefaultGoSlaExpired),
        ..state
    })
}

/// Decide whether product PR delivery may proceed while internal harness work is open (`LAW-05`).
pub fn can_product_delivery_proceed(
    _harness_backlog_open: bool,
    has_security_or_data_loss_blocker: bool,
) -> (allowed: bool)
    ensures
        allowed == !has_security_or_data_loss_blocker,
{
    !has_security_or_data_loss_blocker
}

#[cfg(verus_only)]
proof fn witness_pair_pact_single_exchange_and_no_meta_loop() {
    let init = PairConsultationState {
        header_team: 1,
        pair_team: 2,
        phase: PairConsultationPhase::Proposed,
        exchanges: 0,
        deadline_ms: 900_000,
        resolution: None,
    };
    assert(pair_pact_inv(init));
    let settled = PairConsultationState {
        phase: PairConsultationPhase::Settled,
        exchanges: 1,
        resolution: Some(PairResolution::AdoptedRepoBackedAmendment),
        ..init
    };
    assert(pair_pact_inv(settled));
}

} // verus!
