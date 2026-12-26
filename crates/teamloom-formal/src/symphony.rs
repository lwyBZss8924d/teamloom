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
    PoolUnavailable,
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
    CircuitOwnsPhase,
    LeaseNotHeld,
    PlanConflict,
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

/// Resolve the effective phase at every boundary, even for inconsistent imports.
/// Missing circuit evidence cannot advance a PR through its system-owned phases.
pub fn effective_issue_phase(
    stored: SymphonyPhase,
    is_pr: bool,
    circuit: Option<CircuitState>,
) -> (view: SymphonyPhase)
    ensures
        !is_pr || !is_final_phase_spec(stored) ==> view == stored,
        is_pr && is_final_phase_spec(stored) && circuit is None ==> view == SymphonyPhase::Review,
        is_pr && (view == SymphonyPhase::Lab || view == SymphonyPhase::Accept) ==>
            circuit is Some && circuit->Some_0.status == CircuitStatus::Merged,
{
    if !is_pr || stored == SymphonyPhase::Prepare || stored == SymphonyPhase::Join {
        return stored;
    }
    match circuit {
        Some(c) => derive_pr_symphony_phase(stored, c),
        None => SymphonyPhase::Review,
    }
}

/// Gate each review, lab or acceptance against all historical builders and the PR owner.
/// On success return one known builder for the existing point-accounting transition.
pub fn independent_reviewer(
    actor: u32,
    builders: &[u32],
    owner: Option<u32>,
) -> (r: Result<u32, SymphonyError>)
    ensures
        r is Ok ==> (
            r->Ok_0 != actor && owner != Some(actor)
            && (builders@.contains(r->Ok_0) || owner == Some(r->Ok_0))
            && !builders@.contains(actor)
        ),
        (builders@.len() == 0 && owner is None) ==> r is Err,
        owner != Some(actor) && !builders@.contains(actor)
            && (builders@.len() > 0 || owner is Some) ==> r is Ok,
{
    if owner == Some(actor) {
        return Err(SymphonyError::DistinctReviewerRequired);
    }
    let mut i = 0;
    while i < builders.len()
        invariant
            i <= builders@.len(),
            forall |j: int| 0 <= j < i ==> builders@[j] != actor,
        decreases builders.len() - i,
    {
        if builders[i] == actor {
            return Err(SymphonyError::DistinctReviewerRequired);
        }
        i += 1;
    }
    if !builders.is_empty() {
        assert(builders@.contains(builders@[0]));
        return Ok(builders[0]);
    }
    match owner {
        Some(team) => Ok(team),
        None => Err(SymphonyError::DistinctReviewerRequired),
    }
}

/// Only the current unexpired holder may submit a phase or its acceptance.
pub fn check_submission(
    state: SymphonyIssueState,
    expected: u64,
    is_holder: bool,
    now: u64,
) -> (r: Result<(), SymphonyError>)
    ensures
        r is Ok <==> (
            state.stage == SymphonyStage::Active && state.version == expected && is_holder
            && state.lease_expires_ms is Some && now < state.lease_expires_ms->Some_0
            && (!state.is_pr_kind || (state.phase != SymphonyPhase::Review
                && state.phase != SymphonyPhase::Ci && state.phase != SymphonyPhase::Merge))
        ),
        state.version != expected ==> r == Err(SymphonyError::StaleIssueVersion),
{
    if state.version != expected {
        return Err(SymphonyError::StaleIssueVersion);
    }
    if state.stage != SymphonyStage::Active || !is_holder {
        return Err(SymphonyError::LeaseNotHeld);
    }
    if circuit_controls(state.is_pr_kind, state.phase) {
        return Err(SymphonyError::CircuitOwnsPhase);
    }
    match state.lease_expires_ms {
        Some(end) if now < end => Ok(()),
        _ => Err(SymphonyError::LeaseNotHeld),
    }
}

/// A worker cannot claim or submit any PR phase owned by repository events.
fn circuit_controls(is_pr: bool, phase: SymphonyPhase) -> (yes: bool)
    ensures yes <==> is_pr && (phase == SymphonyPhase::Review
        || phase == SymphonyPhase::Ci || phase == SymphonyPhase::Merge),
{
    is_pr && (phase == SymphonyPhase::Review
        || phase == SymphonyPhase::Ci || phase == SymphonyPhase::Merge)
}

/// Only a first registration inserts. An exact retry observes the current item.
pub fn register_plan(previous_matches: Option<bool>, same_pool: bool) -> (r: Result<bool, SymphonyError>)
    ensures
        r == Ok(true) <==> previous_matches is None && !same_pool,
        r == Ok(false) <==> previous_matches == Some(true),
        previous_matches == Some(false) ==> r == Err(SymphonyError::PlanConflict),
{
    match previous_matches {
        Some(true) => Ok(false),
        Some(false) => Err(SymphonyError::PlanConflict),
        None if same_pool => Err(SymphonyError::BuilderReviewerPoolCollision),
        None => Ok(true),
    }
}

/// A plan amendment may link a change once or adjust an unoffered item's weight.
/// No amendment is allowed during a lease or after the review has completed.
pub fn amend_plan(
    state: SymphonyIssueState, expected: u64, replaces_link: bool, changes_weight: bool, was_claimed: bool,
) -> (r: Result<u64, SymphonyError>)
    ensures
        r is Ok <==> (state.version == expected && state.version < u64::MAX
            && state.stage == SymphonyStage::Backlog && !state.accepted && !replaces_link
            && (state.phase == SymphonyPhase::Prepare || state.phase == SymphonyPhase::Join
                || state.phase == SymphonyPhase::Review)
            && (changes_weight ==> (!was_claimed && state.phase == SymphonyPhase::Prepare))),
        r is Ok ==> r->Ok_0 == state.version + 1,
{
    if state.version != expected {
        return Err(SymphonyError::StaleIssueVersion);
    }
    if state.stage != SymphonyStage::Backlog || state.accepted || replaces_link
        || (state.phase != SymphonyPhase::Prepare && state.phase != SymphonyPhase::Join
            && state.phase != SymphonyPhase::Review)
        || (changes_weight && (was_claimed || state.phase != SymphonyPhase::Prepare)) {
        return Err(SymphonyError::PlanConflict);
    }
    match state.version.checked_add(1) {
        Some(v) => Ok(v),
        None => Err(SymphonyError::VersionOverflow),
    }
}

#[cfg(verus_only)]
fn witness_issue_lifecycle() {
    let state = SymphonyIssueState { is_pr_kind: false, phase: SymphonyPhase::Prepare,
        stage: SymphonyStage::Backlog, builder_pool: 1, review_pool: 2, weight_points: 5,
        version: 1, lease_expires_ms: None, accepted: false };
    let lease = SymphonyIssueState { stage: SymphonyStage::Active, lease_expires_ms: Some(12), ..state };
    let builders = [1u32, 2u32];
    let reviewer = independent_reviewer(3, &builders, None);
    let builder = independent_reviewer(1, &builders, None);
    let submit = check_submission(lease, 1, true, 10);
    let expired = check_submission(lease, 1, true, 12);
    let replay = register_plan(Some(true), false);
    let create = register_plan(None, false);
    let amendment = amend_plan(state, 1, false, true, false);
    let unlinked = effective_issue_phase(SymphonyPhase::Accept, true, None);
    assert(reviewer is Ok && builder is Err && submit is Ok && expired is Err);
    assert(replay == Ok(false) && create == Ok(true) && amendment == Ok(2));
    assert(unlinked == SymphonyPhase::Review);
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
        res is Ok && issue.is_pr_kind ==> (issue.phase != SymphonyPhase::Review
            && issue.phase != SymphonyPhase::Ci && issue.phase != SymphonyPhase::Merge),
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
    if circuit_controls(issue.is_pr_kind, issue.phase) {
        return Err(SymphonyError::CircuitOwnsPhase);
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
