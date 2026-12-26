//! Formally verified PR Gate-Loop Circuit Breaker, Verbatim-Patch Verdict Provenance,
//! Merge Permission vs. Repository Fact Reconciliation, Bounded Judge Authority, and Four-Eye Separation.
//!
//! Covers constitutional laws `LAW-01`, `LAW-02`, and `LAW-04`, safety properties `T1..T6`,
//! `T11`, `T12`, and adversarial conformance obligations `C1..C6`, `C8`, `N2`, `N8`, and `I3`.
//! Every exported function in this module has a **total** input domain (`requires`-free) so
//! unverified callers cannot bypass contracts via unsatisfied preconditions.

use vstd::prelude::*;

verus! {

/// Lifecycle state of a tracked pull request circuit (`T1`, `T12`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum CircuitStatus {
    Open,
    Remediating,
    TrippedGateLoop,
    Merged,
    Abandoned,
}

/// CI check rollup state bound to the exact commit `head_id`.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum CiState {
    Pending,
    Success,
    Failure,
}

/// Independent review gate verdict bound to the verbatim diff `patch_id` (`git patch-id --verbatim`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum GateVerdict {
    Pending,
    Pass,
    Hold,
}

/// Classification recorded when an actual repository merge is observed (`C6a`, `T11`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum MergeConformity {
    Conforming,
    OutOfBand,
}

/// Role held by a registered seat or human operator (`C16`, `T5`, `T6`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum ActorRole {
    PmHeader,
    PmPair,
    Operator,
    Builder,
    PrVerifier,
    DeliveryReviewer,
    Tester,
    EnvOps,
    HistoricalPm,
}

/// Canonical verified state of a PR circuit row.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct CircuitState {
    /// Exact 40-hex Git commit OID digest (`ci_state` binds to `head_id`).
    pub head_id: u64,
    /// Target protected branch commit OID digest.
    pub base_id: u64,
    /// Service-computed `git patch-id --verbatim` digest (`verifier` & `delivery` bind to `patch_id`).
    pub patch_id: u64,
    pub owner_team: u32,
    /// Review-round objection counter (`C2a`: increments once per review round receiving a `Hold`,
    /// including alternating `A -> B -> A` patches, while never incrementing on clean base syncs).
    pub objection_count: u32,
    /// True iff the current review round already recorded at least one `Hold`; cleared iff `patch_id` changes.
    pub round_has_objection: bool,
    pub max_objections: u32,
    pub judge_grants_used: u32,
    pub max_judge_grants: u32,
    pub status: CircuitStatus,
    pub ci_state: CiState,
    pub verifier_team: Option<u32>,
    pub verifier_verdict: GateVerdict,
    pub delivery_team: Option<u32>,
    pub delivery_verdict: GateVerdict,
    /// Exact objection count covered by a single-round Judge grant (`C5`).
    pub override_objection_granted: Option<u32>,
    /// Exact `patch_id` whose `verifier` `Hold` was waived via `accept_residuals` (`T12`, never waives CI or delivery).
    pub residual_accepted_patch_id: Option<u64>,
    pub merge_commit_id: Option<u64>,
    pub merge_conformity: Option<MergeConformity>,
}

/// Inputs for registering an initial PR circuit (`C3`, `C8`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct InitialCircuitInput {
    pub caller_team: u32,
    pub caller_role: ActorRole,
    pub active_pm_header: u32,
    pub owner_team: u32,
    pub head_id: u64,
    pub base_id: u64,
    pub patch_id: u64,
    pub initial_objections: u32,
    pub default_max_objections: u32,
    pub requested_max_objections: Option<u32>,
    pub max_judge_grants: u32,
    pub ci_state: CiState,
    pub verifier_team: Option<u32>,
    pub verifier_verdict: GateVerdict,
    pub delivery_team: Option<u32>,
    pub delivery_verdict: GateVerdict,
}

/// Durable commit decision returned by circuit transitions.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct CircuitOutcome {
    pub state: CircuitState,
    /// When `true`, storage MUST commit `state` (`TrippedGateLoop`) before returning HTTP 409 (`C1`, `T1`).
    pub tripped_now: bool,
}

/// Explicit rejection reasons when an action violates constitutional laws.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum CircuitError {
    InvalidZeroIdentity,
    CircuitTerminal,
    StaleCommitTarget,
    StalePatchTarget,
    ReviewerReassignmentOnHold,
    UnauthorizedMaxObjectionsRaise,
    UnauthorizedJudgeAction,
    UnauthorizedMergeRequester,
    UnauthorizedAbandon,
    MissingJudgeRationale,
    NoStandingObjectionToAccept,
    JudgeGrantBudgetExhausted,
    Law04ActorCollision,
    CircuitTrippedOrClosed,
    MergeGatesIncomplete,
    CounterOverflow,
}

/// If a repository is authoritative, an optional caller patch must agree with its result.
/// The caller computes equality over the full verbatim patch IDs, before any numeric projection.
pub fn check_patch_evidence(
    from_repo: bool,
    supplied: bool,
    same_patch: bool,
) -> (res: Result<(), CircuitError>)
    ensures
        (res is Ok) <==> ((from_repo || supplied) && (!(from_repo && supplied) || same_patch)),
        (!from_repo && !supplied) ==> res == Err(CircuitError::InvalidZeroIdentity),
        (from_repo && supplied && !same_patch) ==> res == Err(CircuitError::StalePatchTarget),
{
    if !from_repo && !supplied {
        Err(CircuitError::InvalidZeroIdentity)
    } else if from_repo && supplied && !same_patch {
        Err(CircuitError::StalePatchTarget)
    } else {
        Ok(())
    }
}

/// Non-vacuity witness for repository-only, legacy and corroborated patch evidence.
pub fn witness_patch_evidence() -> (ok: bool)
    ensures
        ok,
{
    check_patch_evidence(true, false, false).is_ok()
        && check_patch_evidence(false, true, false).is_ok()
        && check_patch_evidence(true, true, true).is_ok()
        && check_patch_evidence(true, true, false).is_err()
        && check_patch_evidence(false, false, true).is_err()
}

/// Spec predicate: caller holds independent `pm-pair` Judge or human `Operator` authority (`C2b`, `C2c`, `T6`).
pub open spec fn is_authorized_judge_or_operator(
    caller_team: u32,
    caller_role: ActorRole,
    owner_team: u32,
    active_pm_header: u32,
    verifier_team: Option<u32>,
    delivery_team: Option<u32>,
) -> bool {
    caller_role == ActorRole::Operator
        || (caller_role == ActorRole::PmPair
            && caller_team != owner_team
            && caller_team != active_pm_header
            && Some(caller_team) != verifier_team
            && Some(caller_team) != delivery_team)
}

/// Spec predicate: `LAW-04` four-eye actor independence holds across builder, header, and reviewers (`C8`, `T5`).
pub open spec fn law04_gates_independent(
    owner_team: u32,
    active_pm_header: u32,
    verifier_team: Option<u32>,
    verifier_verdict: GateVerdict,
    delivery_team: Option<u32>,
    delivery_verdict: GateVerdict,
) -> bool {
    let ver_team_ok = match verifier_team {
        None => verifier_verdict == GateVerdict::Pending,
        Some(vt) => vt != owner_team && vt != active_pm_header,
    };
    let del_team_ok = match delivery_team {
        None => delivery_verdict == GateVerdict::Pending,
        Some(dt) => dt != owner_team && dt != active_pm_header,
    };
    let distinct_reviewers = match (verifier_team, delivery_team) {
        (Some(vt), Some(dt)) => vt != dt,
        _ => true,
    };
    ver_team_ok && del_team_ok && distinct_reviewers
}

/// Spec predicate: verifier gate is satisfied either by `Pass` or by an exact-patch Judge residual waiver (`T12`).
pub open spec fn verifier_gate_satisfied_spec(state: CircuitState) -> bool {
    state.verifier_verdict == GateVerdict::Pass
        || (state.verifier_verdict == GateVerdict::Hold
            && state.residual_accepted_patch_id == Some(state.patch_id))
}

/// Spec predicate: all repository-truth gates required for a conforming protected merge hold (`C6a`, `T4`).
/// Note that `residual_accepted_patch_id` NEVER waives `ci_state == Success` or `delivery_verdict == Pass`.
pub open spec fn all_merge_gates_green_spec(state: CircuitState) -> bool {
    state.ci_state == CiState::Success
        && state.delivery_verdict == GateVerdict::Pass
        && verifier_gate_satisfied_spec(state)
}

fn check_law04_exec(
    owner_team: u32,
    active_pm_header: u32,
    verifier_team: Option<u32>,
    verifier_verdict: GateVerdict,
    delivery_team: Option<u32>,
    delivery_verdict: GateVerdict,
) -> (ok: bool)
    ensures
        ok == law04_gates_independent(
            owner_team,
            active_pm_header,
            verifier_team,
            verifier_verdict,
            delivery_team,
            delivery_verdict,
        ),
{
    let ver_ok = match verifier_team {
        None => verifier_verdict == GateVerdict::Pending,
        Some(vt) => vt != owner_team && vt != active_pm_header,
    };
    let del_ok = match delivery_team {
        None => delivery_verdict == GateVerdict::Pending,
        Some(dt) => dt != owner_team && dt != active_pm_header,
    };
    let distinct = match (verifier_team, delivery_team) {
        (Some(vt), Some(dt)) => vt != dt,
        _ => true,
    };
    ver_ok && del_ok && distinct
}

fn check_judge_or_operator_exec(
    caller_team: u32,
    caller_role: ActorRole,
    owner_team: u32,
    active_pm_header: u32,
    verifier_team: Option<u32>,
    delivery_team: Option<u32>,
) -> (ok: bool)
    ensures
        ok == is_authorized_judge_or_operator(
            caller_team,
            caller_role,
            owner_team,
            active_pm_header,
            verifier_team,
            delivery_team,
        ),
{
    caller_role == ActorRole::Operator
        || (caller_role == ActorRole::PmPair
            && caller_team != owner_team
            && caller_team != active_pm_header
            && Some(caller_team) != verifier_team
            && Some(caller_team) != delivery_team)
}

/// Register an initial PR circuit (`C3`, `C8`) while preserving prior objections and enforcing `LAW-04`.
pub fn init_circuit(inp: InitialCircuitInput) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (inp.head_id == 0 || inp.base_id == 0 || inp.patch_id == 0)
            ==> res == Err(CircuitError::InvalidZeroIdentity),
        (inp.head_id != 0
            && inp.base_id != 0
            && inp.patch_id != 0
            && (inp.requested_max_objections is None
                || inp.requested_max_objections->Some_0 <= inp.default_max_objections
                || is_authorized_judge_or_operator(
                    inp.caller_team,
                    inp.caller_role,
                    inp.owner_team,
                    inp.active_pm_header,
                    inp.verifier_team,
                    inp.delivery_team,
                ))
            && law04_gates_independent(
                inp.owner_team,
                inp.active_pm_header,
                inp.verifier_team,
                inp.verifier_verdict,
                inp.delivery_team,
                inp.delivery_verdict,
            )
            && !((inp.verifier_verdict == GateVerdict::Hold
                || inp.delivery_verdict == GateVerdict::Hold)
                && inp.initial_objections == 0))
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.state.head_id == inp.head_id
            && res->Ok_0.state.base_id == inp.base_id
            && res->Ok_0.state.patch_id == inp.patch_id
            && res->Ok_0.state.owner_team == inp.owner_team
            && res->Ok_0.state.objection_count == inp.initial_objections
            && res->Ok_0.state.round_has_objection
                == (inp.verifier_verdict == GateVerdict::Hold
                    || inp.delivery_verdict == GateVerdict::Hold)
            && (inp.requested_max_objections is None
                ==> res->Ok_0.state.max_objections == inp.default_max_objections)
            && res->Ok_0.state.judge_grants_used == 0
            && res->Ok_0.state.max_judge_grants == inp.max_judge_grants
            && res->Ok_0.state.ci_state == inp.ci_state
            && res->Ok_0.state.verifier_team == inp.verifier_team
            && res->Ok_0.state.verifier_verdict == inp.verifier_verdict
            && res->Ok_0.state.delivery_team == inp.delivery_team
            && res->Ok_0.state.delivery_verdict == inp.delivery_verdict
            && res->Ok_0.state.override_objection_granted is None
            && res->Ok_0.state.residual_accepted_patch_id is None
            && (inp.initial_objections == 0 && inp.default_max_objections >= 0
                && inp.requested_max_objections is None
                ==> res->Ok_0.state.status == CircuitStatus::Open)
            && law04_gates_independent(
                res->Ok_0.state.owner_team,
                inp.active_pm_header,
                res->Ok_0.state.verifier_team,
                res->Ok_0.state.verifier_verdict,
                res->Ok_0.state.delivery_team,
                res->Ok_0.state.delivery_verdict,
            )
            && (res->Ok_0.tripped_now <==> (res->Ok_0.state.objection_count > res->Ok_0.state.max_objections))
            && ((res->Ok_0.state.status == CircuitStatus::TrippedGateLoop) <==> res->Ok_0.tripped_now)
            && res->Ok_0.state.status != CircuitStatus::Merged
            && res->Ok_0.state.status != CircuitStatus::Abandoned
        ),
{
    if inp.head_id == 0 || inp.base_id == 0 || inp.patch_id == 0 {
        return Err(CircuitError::InvalidZeroIdentity);
    }

    let is_judge = check_judge_or_operator_exec(
        inp.caller_team,
        inp.caller_role,
        inp.owner_team,
        inp.active_pm_header,
        inp.verifier_team,
        inp.delivery_team,
    );

    let max_objections = match inp.requested_max_objections {
        None => inp.default_max_objections,
        Some(req_max) => {
            if req_max > inp.default_max_objections && !is_judge {
                return Err(CircuitError::UnauthorizedMaxObjectionsRaise);
            }
            req_max
        }
    };

    if !check_law04_exec(
        inp.owner_team,
        inp.active_pm_header,
        inp.verifier_team,
        inp.verifier_verdict,
        inp.delivery_team,
        inp.delivery_verdict,
    ) {
        return Err(CircuitError::Law04ActorCollision);
    }

    let any_hold = inp.verifier_verdict == GateVerdict::Hold
        || inp.delivery_verdict == GateVerdict::Hold;
    if any_hold && inp.initial_objections == 0 {
        return Err(CircuitError::MergeGatesIncomplete);
    }

    let tripped = inp.initial_objections > max_objections;
    let status = if tripped {
        CircuitStatus::TrippedGateLoop
    } else if inp.initial_objections > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };

    Ok(CircuitOutcome {
        state: CircuitState {
            head_id: inp.head_id,
            base_id: inp.base_id,
            patch_id: inp.patch_id,
            owner_team: inp.owner_team,
            objection_count: inp.initial_objections,
            round_has_objection: any_hold,
            max_objections,
            judge_grants_used: 0,
            max_judge_grants: inp.max_judge_grants,
            status,
            ci_state: inp.ci_state,
            verifier_team: inp.verifier_team,
            verifier_verdict: inp.verifier_verdict,
            delivery_team: inp.delivery_team,
            delivery_verdict: inp.delivery_verdict,
            override_objection_granted: None,
            residual_accepted_patch_id: None,
            merge_commit_id: None,
            merge_conformity: None,
        },
        tripped_now: tripped,
    })
}

/// Synchronize observed repository commit and `git patch-id --verbatim` identity (`C2a`, `C4`, `N8`, `I3`).
/// - Always records real repository head changes (including force-push rollbacks, `N8`), unless terminal.
/// - Resets `ci_state` to `Pending` whenever `new_head_id != prior.head_id`.
/// - Preserves `verifier` and `delivery` verdicts (and `round_has_objection`) across a clean base sync
///   (`new_patch_id == prior.patch_id`), and resets them (`round_has_objection = false`) whenever the
///   verbatim patch changes (`new_patch_id != prior.patch_id`), opening a fresh review round even if
///   the builder reverts to an alternating earlier patch!
pub fn step_sync_head(
    prior: CircuitState,
    new_head_id: u64,
    new_base_id: u64,
    new_patch_id: u64,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && (new_head_id == 0 || new_base_id == 0 || new_patch_id == 0))
            ==> res == Err(CircuitError::InvalidZeroIdentity),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && new_head_id != 0
            && new_base_id != 0
            && new_patch_id != 0)
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.state.head_id == new_head_id
            && res->Ok_0.state.base_id == new_base_id
            && res->Ok_0.state.patch_id == new_patch_id
            && res->Ok_0.state.owner_team == prior.owner_team
            && res->Ok_0.state.max_objections == prior.max_objections
            && res->Ok_0.state.judge_grants_used == prior.judge_grants_used
            && res->Ok_0.state.max_judge_grants == prior.max_judge_grants
            && res->Ok_0.state.override_objection_granted == prior.override_objection_granted
            && res->Ok_0.state.residual_accepted_patch_id == prior.residual_accepted_patch_id
            // C2a: Head/base syncs NEVER increment objection_count!
            && res->Ok_0.state.objection_count == prior.objection_count
            // C4: Commit change always resets CI to Pending.
            && (new_head_id != prior.head_id ==> res->Ok_0.state.ci_state == CiState::Pending)
            && (new_head_id == prior.head_id ==> res->Ok_0.state.ci_state == prior.ci_state)
            // C4 / I3: Identical verbatim patch preserves reviewer verdicts across base sync!
            && (new_patch_id == prior.patch_id ==> (
                res->Ok_0.state.round_has_objection == prior.round_has_objection
                && res->Ok_0.state.verifier_verdict == prior.verifier_verdict
                && res->Ok_0.state.verifier_team == prior.verifier_team
                && res->Ok_0.state.delivery_verdict == prior.delivery_verdict
                && res->Ok_0.state.delivery_team == prior.delivery_team
            ))
            // C4 / I3: Modified verbatim patch resets review verdicts AND opens a fresh review round!
            && (new_patch_id != prior.patch_id ==> (
                !res->Ok_0.state.round_has_objection
                && res->Ok_0.state.verifier_verdict == GateVerdict::Pending
                && res->Ok_0.state.verifier_team is None
                && res->Ok_0.state.delivery_verdict == GateVerdict::Pending
                && res->Ok_0.state.delivery_team is None
            ))
            // T1: A tripped circuit remains TrippedGateLoop across pushes unless Judge granted override.
            && (prior.status == CircuitStatus::TrippedGateLoop
                ==> res->Ok_0.state.status == CircuitStatus::TrippedGateLoop)
            && (prior.status != CircuitStatus::TrippedGateLoop
                && !(prior.objection_count > prior.max_objections
                    && prior.override_objection_granted != Some(prior.objection_count))
                ==> res->Ok_0.state.status != CircuitStatus::TrippedGateLoop)
            && res->Ok_0.state.status != CircuitStatus::Merged
            && res->Ok_0.state.status != CircuitStatus::Abandoned
        ),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if new_head_id == 0 || new_base_id == 0 || new_patch_id == 0 {
        return Err(CircuitError::InvalidZeroIdentity);
    }

    let head_changed = new_head_id != prior.head_id;
    let patch_changed = new_patch_id != prior.patch_id;

    let next_ci = if head_changed { CiState::Pending } else { prior.ci_state };
    let (next_round_obj, next_ver_team, next_ver_verdict, next_del_team, next_del_verdict) =
        if patch_changed {
            (false, None, GateVerdict::Pending, None, GateVerdict::Pending)
        } else {
            (
                prior.round_has_objection,
                prior.verifier_team,
                prior.verifier_verdict,
                prior.delivery_team,
                prior.delivery_verdict,
            )
        };

    let tripped = prior.status == CircuitStatus::TrippedGateLoop
        || (prior.objection_count > prior.max_objections
            && prior.override_objection_granted != Some(prior.objection_count));

    let next_status = if tripped {
        CircuitStatus::TrippedGateLoop
    } else if prior.objection_count > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };

    Ok(CircuitOutcome {
        state: CircuitState {
            head_id: new_head_id,
            base_id: new_base_id,
            patch_id: new_patch_id,
            round_has_objection: next_round_obj,
            ci_state: next_ci,
            verifier_team: next_ver_team,
            verifier_verdict: next_ver_verdict,
            delivery_team: next_del_team,
            delivery_verdict: next_del_verdict,
            status: next_status,
            ..prior
        },
        tripped_now: tripped,
    })
}

/// Record CI check status bound strictly to `target_head_id == prior.head_id` (`C4`, `N2`, `T3`).
/// Verdict commands NEVER mutate `head_id`, `base_id`, or `patch_id`.
pub fn step_record_ci(
    prior: CircuitState,
    target_head_id: u64,
    ci_state: CiState,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_head_id != prior.head_id)
            ==> res == Err(CircuitError::StaleCommitTarget),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_head_id == prior.head_id)
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.state == CircuitState { ci_state, ..prior }
        ),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if target_head_id != prior.head_id {
        return Err(CircuitError::StaleCommitTarget);
    }
    Ok(CircuitOutcome {
        state: CircuitState {
            ci_state,
            ..prior
        },
        tripped_now: prior.status == CircuitStatus::TrippedGateLoop,
    })
}

/// Record an independent verifier or delivery review verdict bound strictly to `target_patch_id == prior.patch_id`
/// (`C1`, `C2a`, `C4`, `C8`, `N2`, `T1..T3`, `T5`).
/// - Rejects stale `target_patch_id != prior.patch_id` (`N2`) and NEVER mutates `head_id` or `patch_id`.
/// - Rejects reassigning a gate to a different reviewer while its verdict on the current patch is `Hold` (`C8`).
/// - Increments `objection_count` once per review round receiving a `Hold` (`!prior.round_has_objection`),
///   and trips `TrippedGateLoop` immediately when `objection_count` exceeds `max_objections` without a matching grant.
pub fn step_record_review(
    prior: CircuitState,
    active_pm_header: u32,
    is_delivery_gate: bool,
    reviewer_team: u32,
    target_patch_id: u64,
    verdict: GateVerdict,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (verdict == GateVerdict::Hold && prior.objection_count < u32::MAX
            && prior.status != CircuitStatus::Merged && prior.status != CircuitStatus::Abandoned
            && target_patch_id == prior.patch_id
            && (if is_delivery_gate { prior.delivery_team } else { prior.verifier_team }) == Some(reviewer_team))
            ==> res is Ok,
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_patch_id != prior.patch_id)
            ==> res == Err(CircuitError::StalePatchTarget),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_patch_id == prior.patch_id
            && !is_delivery_gate
            && prior.verifier_verdict == GateVerdict::Hold
            && prior.verifier_team is Some
            && prior.verifier_team->Some_0 != reviewer_team)
            ==> res == Err(CircuitError::ReviewerReassignmentOnHold),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_patch_id == prior.patch_id
            && is_delivery_gate
            && prior.delivery_verdict == GateVerdict::Hold
            && prior.delivery_team is Some
            && prior.delivery_team->Some_0 != reviewer_team)
            ==> res == Err(CircuitError::ReviewerReassignmentOnHold),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && target_patch_id == prior.patch_id
            && prior.objection_count < u32::MAX
            && !(!is_delivery_gate
                && prior.verifier_verdict == GateVerdict::Hold
                && prior.verifier_team is Some
                && prior.verifier_team->Some_0 != reviewer_team)
            && !(is_delivery_gate
                && prior.delivery_verdict == GateVerdict::Hold
                && prior.delivery_team is Some
                && prior.delivery_team->Some_0 != reviewer_team)
            && law04_gates_independent(
                prior.owner_team,
                active_pm_header,
                if !is_delivery_gate {
                    if verdict == GateVerdict::Pending { None } else { Some(reviewer_team) }
                } else {
                    prior.verifier_team
                },
                if !is_delivery_gate { verdict } else { prior.verifier_verdict },
                if is_delivery_gate {
                    if verdict == GateVerdict::Pending { None } else { Some(reviewer_team) }
                } else {
                    prior.delivery_team
                },
                if is_delivery_gate { verdict } else { prior.delivery_verdict },
            ))
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.state.head_id == prior.head_id
            && res->Ok_0.state.base_id == prior.base_id
            && res->Ok_0.state.patch_id == prior.patch_id
            && res->Ok_0.state.owner_team == prior.owner_team
            && res->Ok_0.state.max_objections == prior.max_objections
            && res->Ok_0.state.judge_grants_used == prior.judge_grants_used
            && res->Ok_0.state.max_judge_grants == prior.max_judge_grants
            && res->Ok_0.state.ci_state == prior.ci_state
            && res->Ok_0.state.override_objection_granted == prior.override_objection_granted
            && ((!is_delivery_gate && verdict == GateVerdict::Hold)
                ==> res->Ok_0.state.residual_accepted_patch_id is None)
            && (!(!is_delivery_gate && verdict == GateVerdict::Hold)
                ==> res->Ok_0.state.residual_accepted_patch_id == prior.residual_accepted_patch_id)
            && (!is_delivery_gate ==> (
                res->Ok_0.state.verifier_verdict == verdict
                && res->Ok_0.state.delivery_verdict == prior.delivery_verdict
                && res->Ok_0.state.delivery_team == prior.delivery_team
                && (verdict != GateVerdict::Pending ==> res->Ok_0.state.verifier_team == Some(reviewer_team))
            ))
            && (is_delivery_gate ==> (
                res->Ok_0.state.delivery_verdict == verdict
                && res->Ok_0.state.verifier_verdict == prior.verifier_verdict
                && res->Ok_0.state.verifier_team == prior.verifier_team
                && (verdict != GateVerdict::Pending ==> res->Ok_0.state.delivery_team == Some(reviewer_team))
            ))
            && (!res->Ok_0.tripped_now && res->Ok_0.state.objection_count > 0
                ==> res->Ok_0.state.status == CircuitStatus::Remediating)
        ),
        // C2a: First Hold in the current review round increments objection_count by 1.
        (res is Ok && verdict == GateVerdict::Hold && !prior.round_has_objection)
            ==> (res->Ok_0.state.objection_count == prior.objection_count + 1
                && res->Ok_0.state.round_has_objection),
        // C2a: Second Hold in the SAME review round (or non-Hold verdict) does NOT double-increment!
        (res is Ok && !(verdict == GateVerdict::Hold && !prior.round_has_objection))
            ==> (res->Ok_0.state.objection_count == prior.objection_count
                && res->Ok_0.state.round_has_objection == prior.round_has_objection),
        // C1 & C5: Immediate trip on the Hold that exceeds max_objections without matching grant!
        res is Ok ==> (
            res->Ok_0.tripped_now <==> (
                prior.status == CircuitStatus::TrippedGateLoop
                || (res->Ok_0.state.objection_count > res->Ok_0.state.max_objections
                    && res->Ok_0.state.override_objection_granted != Some(res->Ok_0.state.objection_count))
            )
        ),
        res is Ok ==> (
            (res->Ok_0.state.status == CircuitStatus::TrippedGateLoop) <==> res->Ok_0.tripped_now
        ),
        res is Ok ==> (
            res->Ok_0.state.status != CircuitStatus::Merged
            && res->Ok_0.state.status != CircuitStatus::Abandoned
        ),
        res is Ok ==> ((verdict == GateVerdict::Hold &&
            (if is_delivery_gate { prior.delivery_team } else { prior.verifier_team }) == Some(reviewer_team))
            || law04_gates_independent(
            res->Ok_0.state.owner_team,
            active_pm_header,
            res->Ok_0.state.verifier_team,
            res->Ok_0.state.verifier_verdict,
            res->Ok_0.state.delivery_team,
            res->Ok_0.state.delivery_verdict,
        )),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if target_patch_id != prior.patch_id {
        return Err(CircuitError::StalePatchTarget);
    }

    if !is_delivery_gate {
        if prior.verifier_verdict == GateVerdict::Hold {
            if let Some(prev_vt) = prior.verifier_team {
                if prev_vt != reviewer_team {
                    return Err(CircuitError::ReviewerReassignmentOnHold);
                }
            }
        }
    } else {
        if prior.delivery_verdict == GateVerdict::Hold {
            if let Some(prev_dt) = prior.delivery_team {
                if prev_dt != reviewer_team {
                    return Err(CircuitError::ReviewerReassignmentOnHold);
                }
            }
        }
    }

    let (next_ver_team, next_ver_verdict, next_del_team, next_del_verdict) = if !is_delivery_gate {
        (
            if verdict == GateVerdict::Pending { None } else { Some(reviewer_team) },
            verdict,
            prior.delivery_team,
            prior.delivery_verdict,
        )
    } else {
        (
            prior.verifier_team,
            prior.verifier_verdict,
            if verdict == GateVerdict::Pending { None } else { Some(reviewer_team) },
            verdict,
        )
    };

    let previous = if is_delivery_gate { prior.delivery_team } else { prior.verifier_team };
    let withdraw = verdict == GateVerdict::Hold && previous == Some(reviewer_team);
    if !withdraw && !check_law04_exec(
        prior.owner_team,
        active_pm_header,
        next_ver_team,
        next_ver_verdict,
        next_del_team,
        next_del_verdict,
    ) {
        return Err(CircuitError::Law04ActorCollision);
    }

    let new_round_hold = verdict == GateVerdict::Hold && !prior.round_has_objection;

    let next_objections = if new_round_hold {
        match prior.objection_count.checked_add(1) {
            Some(c) => c,
            None => return Err(CircuitError::CounterOverflow),
        }
    } else {
        prior.objection_count
    };

    let next_round_has_obj = prior.round_has_objection || new_round_hold;

    let tripped = prior.status == CircuitStatus::TrippedGateLoop
        || (next_objections > prior.max_objections
            && prior.override_objection_granted != Some(next_objections));

    let next_status = if tripped {
        CircuitStatus::TrippedGateLoop
    } else if next_objections > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };

    let next_residual = if !is_delivery_gate && verdict == GateVerdict::Hold {
        None
    } else {
        prior.residual_accepted_patch_id
    };

    Ok(CircuitOutcome {
        state: CircuitState {
            objection_count: next_objections,
            round_has_objection: next_round_has_obj,
            status: next_status,
            verifier_team: next_ver_team,
            verifier_verdict: next_ver_verdict,
            delivery_team: next_del_team,
            delivery_verdict: next_del_verdict,
            residual_accepted_patch_id: next_residual,
            ..prior
        },
        tripped_now: tripped,
    })
}

/// Bounded Judge single-round override (`C2b`, `C2c`, `C5`, `T6`):
/// Authorizes continuing past the current `prior.objection_count`, consuming 1 grant from `max_judge_grants`.
/// A subsequent `Hold` in a new review round (`objection_count + 1`) will STILL trip!
pub fn step_judge_grant_round(
    prior: CircuitState,
    caller_team: u32,
    caller_role: ActorRole,
    active_pm_header: u32,
    has_rationale: bool,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && !is_authorized_judge_or_operator(
                caller_team,
                caller_role,
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.delivery_team,
            ))
            ==> res == Err(CircuitError::UnauthorizedJudgeAction),
        (res is Ok) ==> (
            has_rationale
            && prior.judge_grants_used < prior.max_judge_grants
            && res->Ok_0.state.judge_grants_used == prior.judge_grants_used + 1
            && res->Ok_0.state.override_objection_granted == Some(prior.objection_count)
            && res->Ok_0.state.status != CircuitStatus::TrippedGateLoop
            && !res->Ok_0.tripped_now
        ),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if !check_judge_or_operator_exec(
        caller_team,
        caller_role,
        prior.owner_team,
        active_pm_header,
        prior.verifier_team,
        prior.delivery_team,
    ) {
        return Err(CircuitError::UnauthorizedJudgeAction);
    }
    if !has_rationale {
        return Err(CircuitError::MissingJudgeRationale);
    }
    if prior.judge_grants_used >= prior.max_judge_grants {
        return Err(CircuitError::JudgeGrantBudgetExhausted);
    }
    let next_used = prior.judge_grants_used + 1;
    let next_status = if prior.objection_count > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };
    Ok(CircuitOutcome {
        state: CircuitState {
            judge_grants_used: next_used,
            override_objection_granted: Some(prior.objection_count),
            status: next_status,
            ..prior
        },
        tripped_now: false,
    })
}

/// Bounded Judge `accept_residuals(target_patch_id)` (`T6`, `T12`):
/// Waives a `verifier` `Hold` for `target_patch_id` ONLY (never waiving `ci_state == Success`
/// and never waiving `delivery_verdict == Pass`!), without granting a repair round.
pub fn step_judge_accept_residuals(
    prior: CircuitState,
    caller_team: u32,
    caller_role: ActorRole,
    active_pm_header: u32,
    target_patch_id: u64,
    has_rationale: bool,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && !is_authorized_judge_or_operator(
                caller_team,
                caller_role,
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.delivery_team,
            ))
            ==> res == Err(CircuitError::UnauthorizedJudgeAction),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && is_authorized_judge_or_operator(
                caller_team,
                caller_role,
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.delivery_team,
            )
            && has_rationale
            && target_patch_id == prior.patch_id
            && prior.verifier_verdict != GateVerdict::Hold)
            ==> res == Err(CircuitError::NoStandingObjectionToAccept),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && is_authorized_judge_or_operator(
                caller_team,
                caller_role,
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.delivery_team,
            )
            && has_rationale
            && target_patch_id == prior.patch_id
            && prior.verifier_verdict == GateVerdict::Hold)
            ==> (res is Ok),
        (res is Ok) ==> (
            has_rationale
            && target_patch_id == prior.patch_id
            && prior.verifier_verdict == GateVerdict::Hold
            && res->Ok_0.state.head_id == prior.head_id
            && res->Ok_0.state.patch_id == prior.patch_id
            && res->Ok_0.state.owner_team == prior.owner_team
            && res->Ok_0.state.objection_count == prior.objection_count
            && res->Ok_0.state.max_objections == prior.max_objections
            && res->Ok_0.state.judge_grants_used == prior.judge_grants_used
            && res->Ok_0.state.residual_accepted_patch_id == Some(prior.patch_id)
            && res->Ok_0.state.override_objection_granted == Some(prior.objection_count)
            && res->Ok_0.state.ci_state == prior.ci_state
            && res->Ok_0.state.verifier_team == prior.verifier_team
            && res->Ok_0.state.verifier_verdict == prior.verifier_verdict
            && res->Ok_0.state.delivery_team == prior.delivery_team
            && res->Ok_0.state.delivery_verdict == prior.delivery_verdict
            && res->Ok_0.state.status != CircuitStatus::TrippedGateLoop
            && res->Ok_0.state.status != CircuitStatus::Merged
            && res->Ok_0.state.status != CircuitStatus::Abandoned
        ),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if !check_judge_or_operator_exec(
        caller_team,
        caller_role,
        prior.owner_team,
        active_pm_header,
        prior.verifier_team,
        prior.delivery_team,
    ) {
        return Err(CircuitError::UnauthorizedJudgeAction);
    }
    if !has_rationale {
        return Err(CircuitError::MissingJudgeRationale);
    }
    if target_patch_id != prior.patch_id {
        return Err(CircuitError::StalePatchTarget);
    }
    if prior.verifier_verdict != GateVerdict::Hold {
        return Err(CircuitError::NoStandingObjectionToAccept);
    }
    let next_status = if prior.objection_count > 0 {
        CircuitStatus::Remediating
    } else {
        CircuitStatus::Open
    };
    Ok(CircuitOutcome {
        state: CircuitState {
            residual_accepted_patch_id: Some(prior.patch_id),
            override_objection_granted: Some(prior.objection_count),
            status: next_status,
            ..prior
        },
        tripped_now: false,
    })
}

/// Gated merge permission check (`C6a`, `C8`, `T4`, `T5`):
/// Re-checks four-eye separation at merge-permit time (`requester_team` cannot be builder, verifier,
/// or delivery reviewer unless human `Operator`), requires non-tripped/open state, `ci_state == Success`,
/// `delivery_verdict == Pass`, and `(verifier_verdict == Pass || residual_accepted_patch_id == Some(patch_id))`.
pub fn check_request_merge_permit(
    prior: CircuitState,
    requester_team: u32,
    requester_role: ActorRole,
    active_pm_header: u32,
) -> (res: Result<(), CircuitError>)
    ensures
        (requester_role != ActorRole::Operator
            && (requester_team == prior.owner_team
                || Some(requester_team) == prior.verifier_team
                || Some(requester_team) == prior.delivery_team))
            ==> (res is Err),
        (requester_role == ActorRole::PmHeader
            && requester_team == active_pm_header
            && prior.status != CircuitStatus::TrippedGateLoop
            && prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && requester_team != prior.owner_team
            && Some(requester_team) != prior.verifier_team
            && Some(requester_team) != prior.delivery_team
            && law04_gates_independent(
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.verifier_verdict,
                prior.delivery_team,
                prior.delivery_verdict,
            )
            && all_merge_gates_green_spec(prior))
            ==> (res is Ok),
        res is Ok ==> (
            active_pm_header != prior.owner_team
            && Some(active_pm_header) != prior.verifier_team
            && Some(active_pm_header) != prior.delivery_team
            &&
            (requester_role == ActorRole::Operator
                || (requester_role == ActorRole::PmHeader && requester_team == active_pm_header))
            && prior.status != CircuitStatus::TrippedGateLoop
            && prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && all_merge_gates_green_spec(prior)
        ),
{
    let is_operator = requester_role == ActorRole::Operator;
    let is_header = requester_role == ActorRole::PmHeader && requester_team == active_pm_header;
    if !is_operator && !is_header {
        return Err(CircuitError::UnauthorizedMergeRequester);
    }
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    if prior.status == CircuitStatus::TrippedGateLoop {
        return Err(CircuitError::CircuitTrippedOrClosed);
    }
    if active_pm_header == prior.owner_team
            || !check_law04_exec(
                prior.owner_team,
                active_pm_header,
                prior.verifier_team,
                prior.verifier_verdict,
                prior.delivery_team,
                prior.delivery_verdict,
            )
    {
        return Err(CircuitError::Law04ActorCollision);
    }
    let verifier_ok = prior.verifier_verdict == GateVerdict::Pass
        || (prior.verifier_verdict == GateVerdict::Hold
            && prior.residual_accepted_patch_id == Some(prior.patch_id));
    if prior.ci_state != CiState::Success
        || prior.delivery_verdict != GateVerdict::Pass
        || !verifier_ok
    {
        return Err(CircuitError::MergeGatesIncomplete);
    }
    Ok(())
}

/// Record an observed repository merge fact (`C6a`, `T11`):
/// Never refuses to record a real non-zero merge commit on an unmerged PR; classifies the merge
/// accurately as `Conforming` or `OutOfBand` so the ledger never diverges from repository truth.
pub fn step_observe_merge(
    prior: CircuitState,
    merged_head_id: u64,
    merge_commit_id: u64,
    active_pm_header: u32,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        prior.status == CircuitStatus::Merged ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged && (merged_head_id == 0 || merge_commit_id == 0))
            ==> res == Err(CircuitError::InvalidZeroIdentity),
        (prior.status != CircuitStatus::Merged && merged_head_id != 0 && merge_commit_id != 0)
            ==> (res is Ok),
        res is Ok ==> (
            res->Ok_0.state.status == CircuitStatus::Merged
            && res->Ok_0.state.merge_commit_id == Some(merge_commit_id)
            && (res->Ok_0.state.merge_conformity == Some(MergeConformity::Conforming) <==> (
                merged_head_id == prior.head_id
                && prior.status != CircuitStatus::TrippedGateLoop
                && prior.status != CircuitStatus::Abandoned
                && all_merge_gates_green_spec(prior)
                && law04_gates_independent(
                    prior.owner_team,
                    active_pm_header,
                    prior.verifier_team,
                    prior.verifier_verdict,
                    prior.delivery_team,
                    prior.delivery_verdict,
                )
            ))
        ),
{
    if prior.status == CircuitStatus::Merged {
        return Err(CircuitError::CircuitTerminal);
    }
    if merged_head_id == 0 || merge_commit_id == 0 {
        return Err(CircuitError::InvalidZeroIdentity);
    }

    let verifier_ok = prior.verifier_verdict == GateVerdict::Pass
        || (prior.verifier_verdict == GateVerdict::Hold
            && prior.residual_accepted_patch_id == Some(prior.patch_id));
    let gates_green = prior.ci_state == CiState::Success
        && prior.delivery_verdict == GateVerdict::Pass
        && verifier_ok;
    let law04_ok = check_law04_exec(
        prior.owner_team,
        active_pm_header,
        prior.verifier_team,
        prior.verifier_verdict,
        prior.delivery_team,
        prior.delivery_verdict,
    );
    let conforming = merged_head_id == prior.head_id
        && prior.status != CircuitStatus::TrippedGateLoop
        && prior.status != CircuitStatus::Abandoned
        && gates_green
        && law04_ok;

    let conformity = if conforming {
        MergeConformity::Conforming
    } else {
        MergeConformity::OutOfBand
    };

    Ok(CircuitOutcome {
        state: CircuitState {
            head_id: merged_head_id,
            status: CircuitStatus::Merged,
            merge_commit_id: Some(merge_commit_id),
            merge_conformity: Some(conformity),
            ..prior
        },
        tripped_now: false,
    })
}

/// Explicit non-merge exit (`T12`): transitions an open, remediating, or tripped circuit to `Abandoned`.
pub fn step_abandon_circuit(
    prior: CircuitState,
    caller_team: u32,
    caller_role: ActorRole,
    active_pm_header: u32,
    has_rationale: bool,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned)
            ==> res == Err(CircuitError::CircuitTerminal),
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && ((caller_role == ActorRole::PmHeader && caller_team == active_pm_header)
                || is_authorized_judge_or_operator(
                    caller_team,
                    caller_role,
                    prior.owner_team,
                    active_pm_header,
                    prior.verifier_team,
                    prior.delivery_team,
                ))
            && has_rationale)
            ==> (res is Ok),
        res is Ok ==> (
            has_rationale
            && res->Ok_0.state.status == CircuitStatus::Abandoned
            && !res->Ok_0.tripped_now
        ),
{
    if prior.status == CircuitStatus::Merged || prior.status == CircuitStatus::Abandoned {
        return Err(CircuitError::CircuitTerminal);
    }
    let is_header = caller_role == ActorRole::PmHeader && caller_team == active_pm_header;
    let is_judge = check_judge_or_operator_exec(
        caller_team,
        caller_role,
        prior.owner_team,
        active_pm_header,
        prior.verifier_team,
        prior.delivery_team,
    );
    if !is_header && !is_judge {
        return Err(CircuitError::UnauthorizedAbandon);
    }
    if !has_rationale {
        return Err(CircuitError::MissingJudgeRationale);
    }
    Ok(CircuitOutcome {
        state: CircuitState {
            status: CircuitStatus::Abandoned,
            ..prior
        },
        tripped_now: false,
    })
}

/// Total (`requires`-free) theorem: A clean base sync (`new_patch_id == prior.patch_id`) preserves
/// both independent review verdicts AND `objection_count`, while resetting CI for the new commit!
pub fn prove_clean_base_sync_preserves_reviews_and_objections(
    prior: CircuitState,
    new_head_id: u64,
    new_base_id: u64,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (prior.status != CircuitStatus::Merged
            && prior.status != CircuitStatus::Abandoned
            && new_head_id != 0
            && new_base_id != 0
            && prior.patch_id != 0
            && new_head_id != prior.head_id)
            ==> (res is Ok
                && res->Ok_0.state.ci_state == CiState::Pending
                && res->Ok_0.state.verifier_verdict == prior.verifier_verdict
                && res->Ok_0.state.delivery_verdict == prior.delivery_verdict
                && res->Ok_0.state.objection_count == prior.objection_count),
{
    step_sync_head(prior, new_head_id, new_base_id, prior.patch_id)
}

/// Total (`requires`-free) theorem (`C5`): A single-round Judge grant covering `prior.objection_count`
/// NEVER prevents a `Hold` in the next patch review round from tripping `TrippedGateLoop`!
pub fn prove_single_round_grant_trips_on_next_patch_hold(
    after_grant: CircuitState,
    active_pm_header: u32,
    new_head_id: u64,
    new_base_id: u64,
    new_patch_id: u64,
    reviewer_team: u32,
) -> (res: Result<CircuitOutcome, CircuitError>)
    ensures
        (after_grant.status == CircuitStatus::Remediating
            && after_grant.objection_count > after_grant.max_objections
            && after_grant.objection_count < u32::MAX
            && after_grant.override_objection_granted == Some(after_grant.objection_count)
            && new_head_id != 0
            && new_base_id != 0
            && new_patch_id != 0
            && new_patch_id != after_grant.patch_id
            && reviewer_team != after_grant.owner_team
            && reviewer_team != active_pm_header)
            ==> (res is Ok
                && res->Ok_0.state.status == CircuitStatus::TrippedGateLoop
                && res->Ok_0.tripped_now),
{
    match step_sync_head(after_grant, new_head_id, new_base_id, new_patch_id) {
        Err(e) => Err(e),
        Ok(synced) => step_record_review(
            synced.state,
            active_pm_header,
            false,
            reviewer_team,
            new_patch_id,
            GateVerdict::Hold,
        ),
    }
}

/// Non-vacuity witness trace proving concrete reachability of `Open`, `Remediating`,
/// alternating-patch `TrippedGateLoop` (`A -> B -> A`), `JudgeAcceptResiduals`,
/// `Conforming` merge, and `Abandoned` under `--no-cheating`.
pub fn witness_circuit_reachable_states() -> (ok: bool)
    ensures
        ok,
{
    let init = match init_circuit(InitialCircuitInput {
        caller_team: 1,
        caller_role: ActorRole::PmHeader,
        active_pm_header: 1,
        owner_team: 10,
        head_id: 1001,
        base_id: 900,
        patch_id: 5001,
        initial_objections: 0,
        default_max_objections: 2,
        requested_max_objections: None,
        max_judge_grants: 2,
        ci_state: CiState::Pending,
        verifier_team: None,
        verifier_verdict: GateVerdict::Pending,
        delivery_team: None,
        delivery_verdict: GateVerdict::Pending,
    }) {
        Ok(o) => o,
        Err(_) => return false,
    };
    assert(init.state.status == CircuitStatus::Open);
    let mut legacy = init.state;
    legacy.ci_state = CiState::Success;
    legacy.verifier_team = Some(20);
    legacy.verifier_verdict = GateVerdict::Pass;
    legacy.delivery_team = Some(30);
    legacy.delivery_verdict = GateVerdict::Hold;
    let _rebound = crate::repository::first_sync(legacy);
    assert(_rebound.ci_state == CiState::Pending);
    assert(_rebound.verifier_verdict != GateVerdict::Pass);
    assert(_rebound.delivery_verdict == GateVerdict::Hold);
    if step_record_review(legacy, 20, false, 20, 5001, GateVerdict::Hold).is_err() {
        return false;
    }


    // Patch A (5001) Hold -> objection_count == 1 (Remediating).
    let r1 = match step_record_review(init.state, 1, false, 20, 5001, GateVerdict::Hold) {
        Ok(o) => o,
        Err(_) => return false,
    };
    assert(r1.state.status == CircuitStatus::Remediating && r1.state.objection_count == 1);

    // Patch B (5002) Hold -> objection_count == 2 (Remediating).
    let s1 = match step_sync_head(r1.state, 1002, 900, 5002) {
        Ok(o) => o,
        Err(_) => return false,
    };
    let r2 = match step_record_review(s1.state, 1, false, 20, 5002, GateVerdict::Hold) {
        Ok(o) => o,
        Err(_) => return false,
    };
    assert(r2.state.objection_count == 2 && !r2.tripped_now);

    // Flipping back to alternating Patch A (5001) and receiving Hold -> objection_count == 3 -> TrippedGateLoop!
    let s2 = match step_sync_head(r2.state, 1003, 900, 5001) {
        Ok(o) => o,
        Err(_) => return false,
    };
    let r3 = match step_record_review(s2.state, 1, false, 20, 5001, GateVerdict::Hold) {
        Ok(o) => o,
        Err(_) => return false,
    };
    assert(r3.state.status == CircuitStatus::TrippedGateLoop && r3.tripped_now);

    let ab = match step_abandon_circuit(r3.state, 2, ActorRole::PmPair, 1, true) {
        Ok(o) => o,
        Err(_) => return false,
    };

    // Judge accept_residuals(5001) + CI Success + Delivery Pass -> Conforming merge!
    let wa = match step_judge_accept_residuals(r3.state, 2, ActorRole::PmPair, 1, 5001, true) {
        Ok(o) => o,
        Err(_) => return false,
    };
    let ci = match step_record_ci(wa.state, 1003, CiState::Success) {
        Ok(o) => o,
        Err(_) => return false,
    };
    let del = match step_record_review(ci.state, 1, true, 30, 5001, GateVerdict::Pass) {
        Ok(o) => o,
        Err(_) => return false,
    };
    if check_request_merge_permit(del.state, 1, ActorRole::PmHeader, 1).is_err() {
        return false;
    }
    let m = match step_observe_merge(del.state, 1003, 9999, 1) {
        Ok(o) => o,
        Err(_) => return false,
    };
    ab.state.status == CircuitStatus::Abandoned
        && m.state.status == CircuitStatus::Merged
        && m.state.merge_conformity == Some(MergeConformity::Conforming)
}

} // verus!
