//! Formally verified Symphony PM Orchestrator State Machine (Pools, Single-Truth Circuit Phase View,
//! Leases, Timeout Fencing, Recovery, and Point Accounting).
//!
//! Unifies Symphony work-item orchestration with `teamloom`'s PR Circuit Breaker:
//! - For PR-backed work items, `Review`, `Ci`, and `Merge` phases are derived directly from the
//!   single authoritative `CircuitState` (`derive_pr_symphony_phase`), eliminating any possibility
//!   of split-brain disagreement between Symphony and the PR Circuit!
//! - Mandatory `builder_pool != review_pool` separation on final verification/integration phases.
//! - Concurrency and budget ceilings (`active_per_pool`, `active_all`, `open_trees`,
//!   `final_check_wip`, `merge_queues`, `lab_slots`, `used_ms < cap_ms`).
//! - Lease timeout fencing (`Active -> Uncertain` when `now_ms >= lease_expires_ms`), preventing
//!   duplicate offers until explicit `Recover` after verified worker termination.
//! - Point accounting (`Accept` advances accepted points; `Invalidate` reverses disproved points).

#![allow(clippy::match_like_matches_macro)]

use crate::circuit::{CiState, CircuitState, CircuitStatus, GateVerdict};
use vstd::prelude::*;

verus! {

/// Ordered phases of a Symphony-managed engineering task.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SymphonyPhase {
    Prepare,
    Join,
    Review,
    Ci,
    Merge,
    Lab,
    Accept,
}

/// Lifecycle stage of a Symphony issue attempt.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SymphonyStage {
    Backlog,
    Offered,
    Active,
    /// Timeout fenced the lease, but termination of the original runner is not yet proved.
    Uncertain,
    Accepted,
    Canceled,
    Invalidated,
}

/// Symphony project operating mode.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum ProjectMode {
    Frozen,
    ActiveBuild,
}

/// Concurrency and capacity ceilings configured for a Symphony project.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct CapacityCeilings {
    pub active_per_pool: u32,
    pub active_all: u32,
    pub open_trees: u32,
    pub final_check_wip: u32,
    pub merge_queues: u32,
    pub lab_slots: u32,
}

/// Live occupancy observation used by the Symphony scheduler before offering/claiming work.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct OccupancySnapshot {
    pub pool_active: u32,
    pub total_active: u32,
    pub open_trees: u32,
    pub final_check_wip: u32,
    pub merge_active: u32,
    pub lab_active: u32,
    pub pool_used_ms: u64,
    pub pool_cap_ms: u64,
    pub unresolved_dependencies: u32,
}

/// Symphony issue state tracked by the orchestrator.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct SymphonyIssueState {
    pub is_pr_kind: bool,
    pub phase: SymphonyPhase,
    pub stage: SymphonyStage,
    pub builder_pool: u32,
    pub review_pool: u32,
    pub weight_points: u32,
    pub version: u64,
    pub lease_expires_ms: Option<u64>,
    pub accepted: bool,
}

/// Refusal reasons returned by the Symphony policy and transition kernel.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SymphonyError {
    ProjectFrozen,
    StageNotEligible,
    UncertainRequiresRecovery,
    BuilderReviewerPoolCollision,
    UnresolvedDependencies,
    PoolCapacityExhausted,
    GlobalConcurrencyExhausted,
    OpenTreesExhausted,
    FinalWipExhausted,
    MergeSlotExhausted,
    LabSlotExhausted,
    PoolBudgetExhausted,
    StaleIssueVersion,
    InvalidTransition,
    DistinctReviewerRequired,
    PointsUnderflow,
    VersionOverflow,
}

/// Spec predicate: phase belongs to the independent verification/integration tail (`Review..Accept`).
pub open spec fn is_final_phase_spec(phase: SymphonyPhase) -> bool {
    match phase {
        SymphonyPhase::Prepare | SymphonyPhase::Join => false,
        SymphonyPhase::Review
        | SymphonyPhase::Ci
        | SymphonyPhase::Merge
        | SymphonyPhase::Lab
        | SymphonyPhase::Accept => true,
    }
}

/// Derive the authoritative 7-phase Symphony view for a PR-backed work item directly from its
/// single `CircuitState` record, preventing duplicate or conflicting `Review`/`Ci`/`Merge` state!
pub fn derive_pr_symphony_phase(
    work_phase: SymphonyPhase,
    circuit: CircuitState,
) -> (view: SymphonyPhase)
    ensures
        (work_phase == SymphonyPhase::Prepare || work_phase == SymphonyPhase::Join)
            ==> view == work_phase,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && circuit.status == CircuitStatus::Merged
            && work_phase == SymphonyPhase::Accept)
            ==> view == SymphonyPhase::Accept,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && circuit.status == CircuitStatus::Merged
            && work_phase != SymphonyPhase::Accept)
            ==> view == SymphonyPhase::Lab,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && (circuit.status == CircuitStatus::TrippedGateLoop
                || circuit.status == CircuitStatus::Abandoned))
            ==> view == SymphonyPhase::Review,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && circuit.status != CircuitStatus::Merged
            && circuit.status != CircuitStatus::TrippedGateLoop
            && circuit.status != CircuitStatus::Abandoned
            && !(crate::circuit::verifier_gate_satisfied_spec(circuit)
                && circuit.delivery_verdict == GateVerdict::Pass))
            ==> view == SymphonyPhase::Review,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && circuit.status != CircuitStatus::Merged
            && circuit.status != CircuitStatus::TrippedGateLoop
            && circuit.status != CircuitStatus::Abandoned
            && crate::circuit::verifier_gate_satisfied_spec(circuit)
            && circuit.delivery_verdict == GateVerdict::Pass
            && circuit.ci_state != CiState::Success)
            ==> view == SymphonyPhase::Ci,
        (work_phase != SymphonyPhase::Prepare
            && work_phase != SymphonyPhase::Join
            && circuit.status != CircuitStatus::Merged
            && circuit.status != CircuitStatus::TrippedGateLoop
            && circuit.status != CircuitStatus::Abandoned
            && crate::circuit::verifier_gate_satisfied_spec(circuit)
            && circuit.delivery_verdict == GateVerdict::Pass
            && circuit.ci_state == CiState::Success)
            ==> view == SymphonyPhase::Merge,
{
    match work_phase {
        SymphonyPhase::Prepare | SymphonyPhase::Join => work_phase,
        _ => {
            if circuit.status == CircuitStatus::Merged {
                if work_phase == SymphonyPhase::Accept {
                    SymphonyPhase::Accept
                } else {
                    SymphonyPhase::Lab
                }
            } else if circuit.status == CircuitStatus::TrippedGateLoop
                || circuit.status == CircuitStatus::Abandoned
            {
                SymphonyPhase::Review
            } else {
                let ver_ok = circuit.verifier_verdict == GateVerdict::Pass
                    || (circuit.verifier_verdict == GateVerdict::Hold
                        && circuit.residual_accepted_patch_id == Some(circuit.patch_id));
                let reviews_ok = ver_ok && circuit.delivery_verdict == GateVerdict::Pass;
                if !reviews_ok {
                    SymphonyPhase::Review
                } else if circuit.ci_state != CiState::Success {
                    SymphonyPhase::Ci
                } else {
                    SymphonyPhase::Merge
                }
            }
        }
    }
}

/// Select the assigned execution pool for `phase` (`Prepare`/`Join` -> `builder_pool`,
/// `Review..Accept` -> `review_pool`).
pub fn pool_for_phase(
    builder_pool: u32,
    review_pool: u32,
    phase: SymphonyPhase,
) -> (pool: u32)
    ensures
        !is_final_phase_spec(phase) ==> pool == builder_pool,
        is_final_phase_spec(phase) ==> pool == review_pool,
{
    match phase {
        SymphonyPhase::Prepare | SymphonyPhase::Join => builder_pool,
        SymphonyPhase::Review
        | SymphonyPhase::Ci
        | SymphonyPhase::Merge
        | SymphonyPhase::Lab
        | SymphonyPhase::Accept => review_pool,
    }
}

/// Advance to the next phase along the PR (7-phase) or operation (4-phase) chain.
pub fn next_symphony_phase(is_pr_kind: bool, cur: SymphonyPhase) -> (next: Option<SymphonyPhase>)
    ensures
        cur == SymphonyPhase::Accept ==> next is None,
        (!is_pr_kind && cur == SymphonyPhase::Review) ==> next == Some(SymphonyPhase::Accept),
        (is_pr_kind && cur == SymphonyPhase::Review) ==> next == Some(SymphonyPhase::Ci),
{
    match cur {
        SymphonyPhase::Prepare => Some(SymphonyPhase::Join),
        SymphonyPhase::Join => Some(SymphonyPhase::Review),
        SymphonyPhase::Review => {
            if is_pr_kind {
                Some(SymphonyPhase::Ci)
            } else {
                Some(SymphonyPhase::Accept)
            }
        }
        SymphonyPhase::Ci => Some(SymphonyPhase::Merge),
        SymphonyPhase::Merge => Some(SymphonyPhase::Lab),
        SymphonyPhase::Lab => Some(SymphonyPhase::Accept),
        SymphonyPhase::Accept => None,
    }
}

/// Verified Symphony dispatch eligibility check across project mode, stage fencing,
/// pool independence, dependency DAG, concurrency ceilings, and pool time budget.
pub fn check_dispatch_eligibility(
    mode: ProjectMode,
    issue: SymphonyIssueState,
    ceilings: CapacityCeilings,
    occ: OccupancySnapshot,
) -> (res: Result<u32, SymphonyError>)
    ensures
        mode == ProjectMode::Frozen ==> res == Err(SymphonyError::ProjectFrozen),
        (mode != ProjectMode::Frozen && issue.stage == SymphonyStage::Uncertain)
            ==> res == Err(SymphonyError::UncertainRequiresRecovery),
        (res is Ok && is_final_phase_spec(issue.phase))
            ==> (issue.builder_pool != issue.review_pool && res->Ok_0 == issue.review_pool),
        res is Ok ==> (
            occ.unresolved_dependencies == 0
            && occ.pool_active < ceilings.active_per_pool
            && occ.total_active < ceilings.active_all
            && occ.open_trees < ceilings.open_trees
            && occ.pool_used_ms < occ.pool_cap_ms
        ),
{
    if mode == ProjectMode::Frozen {
        return Err(SymphonyError::ProjectFrozen);
    }
    if issue.stage == SymphonyStage::Uncertain {
        return Err(SymphonyError::UncertainRequiresRecovery);
    }
    if issue.stage != SymphonyStage::Backlog && issue.stage != SymphonyStage::Offered {
        return Err(SymphonyError::StageNotEligible);
    }
    let is_final = match issue.phase {
        SymphonyPhase::Prepare | SymphonyPhase::Join => false,
        _ => true,
    };
    if is_final && issue.builder_pool == issue.review_pool {
        return Err(SymphonyError::BuilderReviewerPoolCollision);
    }
    if occ.unresolved_dependencies > 0 {
        return Err(SymphonyError::UnresolvedDependencies);
    }
    if occ.pool_active >= ceilings.active_per_pool {
        return Err(SymphonyError::PoolCapacityExhausted);
    }
    if occ.total_active >= ceilings.active_all {
        return Err(SymphonyError::GlobalConcurrencyExhausted);
    }
    if occ.open_trees >= ceilings.open_trees {
        return Err(SymphonyError::OpenTreesExhausted);
    }
    if is_final && occ.final_check_wip >= ceilings.final_check_wip {
        return Err(SymphonyError::FinalWipExhausted);
    }
    if issue.phase == SymphonyPhase::Merge && occ.merge_active >= ceilings.merge_queues {
        return Err(SymphonyError::MergeSlotExhausted);
    }
    if issue.phase == SymphonyPhase::Lab && occ.lab_active >= ceilings.lab_slots {
        return Err(SymphonyError::LabSlotExhausted);
    }
    if occ.pool_used_ms >= occ.pool_cap_ms {
        return Err(SymphonyError::PoolBudgetExhausted);
    }
    Ok(pool_for_phase(issue.builder_pool, issue.review_pool, issue.phase))
}

/// Verified lease-timeout fencing (`Active -> Uncertain` when `now_ms >= expires_ms`).
pub fn check_lease_timeout(
    issue: SymphonyIssueState,
    now_ms: u64,
) -> (res: Result<(SymphonyIssueState, bool), SymphonyError>)
    ensures
        (res is Ok
            && issue.stage != SymphonyStage::Uncertain
            && issue.lease_expires_ms is Some
            && now_ms >= issue.lease_expires_ms->Some_0)
            ==> (res->Ok_0.1
                && res->Ok_0.0.stage == SymphonyStage::Uncertain
                && res->Ok_0.0.version == issue.version + 1),
        (res is Ok
            && (issue.stage == SymphonyStage::Uncertain
                || issue.lease_expires_ms is None
                || now_ms < issue.lease_expires_ms->Some_0))
            ==> (!res->Ok_0.1 && res->Ok_0.0 == issue),
{
    if issue.stage != SymphonyStage::Uncertain {
        if let Some(exp) = issue.lease_expires_ms {
            if now_ms >= exp {
                let next_ver = match issue.version.checked_add(1) {
                    Some(v) => v,
                    None => return Err(SymphonyError::VersionOverflow),
                };
                return Ok((
                    SymphonyIssueState {
                        stage: SymphonyStage::Uncertain,
                        version: next_ver,
                        ..issue
                    },
                    true,
                ));
            }
        }
    }
    Ok((issue, false))
}

/// Verified `Recover` from `Uncertain` back to `Backlog` after actual worker termination is verified.
pub fn step_recover_uncertain(
    issue: SymphonyIssueState,
    expected_version: u64,
    termination_verified: bool,
) -> (res: Result<SymphonyIssueState, SymphonyError>)
    ensures
        expected_version != issue.version ==> res == Err(SymphonyError::StaleIssueVersion),
        (expected_version == issue.version && issue.stage != SymphonyStage::Uncertain)
            ==> res == Err(SymphonyError::InvalidTransition),
        (expected_version == issue.version
            && issue.stage == SymphonyStage::Uncertain
            && !termination_verified)
            ==> res == Err(SymphonyError::UncertainRequiresRecovery),
        res is Ok ==> (
            res->Ok_0.stage == SymphonyStage::Backlog
            && res->Ok_0.lease_expires_ms is None
            && res->Ok_0.version == issue.version + 1
        ),
{
    if expected_version != issue.version {
        return Err(SymphonyError::StaleIssueVersion);
    }
    if issue.stage != SymphonyStage::Uncertain {
        return Err(SymphonyError::InvalidTransition);
    }
    if !termination_verified {
        return Err(SymphonyError::UncertainRequiresRecovery);
    }
    let next_ver = match issue.version.checked_add(1) {
        Some(v) => v,
        None => return Err(SymphonyError::VersionOverflow),
    };
    Ok(SymphonyIssueState {
        stage: SymphonyStage::Backlog,
        lease_expires_ms: None,
        version: next_ver,
        ..issue
    })
}

/// Verified `Accept` point accounting: requires `phase == Accept`, `stage == Active`,
/// `builder_actor != reviewer_actor`, marks `stage = Accepted`, and advances `project_points`.
pub fn step_accept_issue(
    issue: SymphonyIssueState,
    expected_version: u64,
    builder_actor: u32,
    reviewer_actor: u32,
    project_points: u32,
) -> (res: Result<(SymphonyIssueState, u32), SymphonyError>)
    ensures
        expected_version != issue.version ==> res == Err(SymphonyError::StaleIssueVersion),
        (expected_version == issue.version
            && issue.phase == SymphonyPhase::Accept
            && issue.stage == SymphonyStage::Active
            && !issue.accepted
            && builder_actor == reviewer_actor)
            ==> res == Err(SymphonyError::DistinctReviewerRequired),
        res is Ok ==> (
            builder_actor != reviewer_actor
            && res->Ok_0.0.stage == SymphonyStage::Accepted
            && res->Ok_0.0.accepted
            && res->Ok_0.0.lease_expires_ms is None
            && res->Ok_0.1 == project_points + issue.weight_points
        ),
{
    if expected_version != issue.version {
        return Err(SymphonyError::StaleIssueVersion);
    }
    if issue.phase != SymphonyPhase::Accept || issue.stage != SymphonyStage::Active || issue.accepted {
        return Err(SymphonyError::InvalidTransition);
    }
    if builder_actor == reviewer_actor {
        return Err(SymphonyError::DistinctReviewerRequired);
    }
    let next_ver = match issue.version.checked_add(1) {
        Some(v) => v,
        None => return Err(SymphonyError::VersionOverflow),
    };
    let next_pts = match project_points.checked_add(issue.weight_points) {
        Some(p) => p,
        None => return Err(SymphonyError::VersionOverflow),
    };
    Ok((
        SymphonyIssueState {
            stage: SymphonyStage::Accepted,
            accepted: true,
            lease_expires_ms: None,
            version: next_ver,
            ..issue
        },
        next_pts,
    ))
}

/// Reverse a disproved acceptance (`Accepted -> Invalidated`) and deduct points safely.
pub fn step_invalidate_acceptance(
    issue: SymphonyIssueState,
    expected_version: u64,
    project_points: u32,
) -> (res: Result<(SymphonyIssueState, u32), SymphonyError>)
    ensures
        expected_version != issue.version ==> res == Err(SymphonyError::StaleIssueVersion),
        res is Ok ==> (
            issue.stage == SymphonyStage::Accepted
            && !res->Ok_0.0.accepted
            && res->Ok_0.0.stage == SymphonyStage::Invalidated
            && res->Ok_0.1 + issue.weight_points == project_points
        ),
{
    if expected_version != issue.version {
        return Err(SymphonyError::StaleIssueVersion);
    }
    if issue.stage != SymphonyStage::Accepted || !issue.accepted {
        return Err(SymphonyError::InvalidTransition);
    }
    let next_pts = match project_points.checked_sub(issue.weight_points) {
        Some(p) => p,
        None => return Err(SymphonyError::PointsUnderflow),
    };
    let next_ver = match issue.version.checked_add(1) {
        Some(v) => v,
        None => return Err(SymphonyError::VersionOverflow),
    };
    Ok((
        SymphonyIssueState {
            stage: SymphonyStage::Invalidated,
            accepted: false,
            lease_expires_ms: None,
            version: next_ver,
            ..issue
        },
        next_pts,
    ))
}

} // verus!
