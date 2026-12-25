//! Formally verified Code-Mode Replay Journal, Bilateral Law Ratification (`C7`),
//! and Terminal Teamwork Run Invariants (`N10`).

use vstd::prelude::*;

verus! {

/// Outcome of querying the deterministic Code-Mode replay journal for `(task_id, call_key)`.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum JournalLookup {
    Miss,
    HitCached,
    DivergenceConflict,
}

/// Lifecycle state of a `pm_scrum` or `dynamic_teamwork` run (`N10`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum TeamworkRunState {
    Planned,
    Running,
    Verifying,
    Completed,
    Halted,
}

/// Refusal reasons for constitutional law ratification (`C7a`, `C7b`) and run transitions (`N10`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum GovernanceError {
    MissingPmHeaderRatifier,
    MissingPmPairRatifier,
    SameTeamBilateralCollision,
    NonMonotonicLawVersion,
    ZeroLawVersion,
    RunAlreadyTerminal,
}

/// Verified deterministic replay journal lookup:
/// - `None` -> `Miss` (execute step once and commit result).
/// - `Some(h)` with `h == call_args_hash` -> `HitCached` (skip re-execution on replay/handoff).
/// - `Some(h)` with `h != call_args_hash` -> `DivergenceConflict` (reject divergent replay path!).
pub fn lookup_replay_journal(
    committed_args_hash: Option<u64>,
    call_args_hash: u64,
) -> (res: JournalLookup)
    ensures
        committed_args_hash is None ==> res == JournalLookup::Miss,
        committed_args_hash == Some(call_args_hash) ==> res == JournalLookup::HitCached,
        (committed_args_hash is Some && committed_args_hash->Some_0 != call_args_hash)
            ==> res == JournalLookup::DivergenceConflict,
{
    match committed_args_hash {
        None => JournalLookup::Miss,
        Some(h) => {
            if h == call_args_hash {
                JournalLookup::HitCached
            } else {
                JournalLookup::DivergenceConflict
            }
        }
    }
}

/// Verified bilateral constitutional law ratification (`C7a`, `C7b`):
/// - Requires an active `pm-header` AND a distinct active `pm-pair`.
/// - Requires `new_version >= 1` and strictly `new_version > prior_version` when updating an existing law.
pub fn validate_law_ratification(
    header_holds_pm_header: bool,
    pair_holds_pm_pair: bool,
    header_team: u32,
    pair_team: u32,
    prior_version: Option<u32>,
    new_version: u32,
) -> (res: Result<u32, GovernanceError>)
    ensures
        !header_holds_pm_header ==> res == Err(GovernanceError::MissingPmHeaderRatifier),
        (header_holds_pm_header && !pair_holds_pm_pair)
            ==> res == Err(GovernanceError::MissingPmPairRatifier),
        (header_holds_pm_header && pair_holds_pm_pair && header_team == pair_team)
            ==> res == Err(GovernanceError::SameTeamBilateralCollision),
        (res is Ok && prior_version is Some) ==> new_version > prior_version->Some_0,
        res is Ok ==> (
            header_holds_pm_header
            && pair_holds_pm_pair
            && header_team != pair_team
            && new_version >= 1
            && res->Ok_0 == new_version
        ),
{
    if !header_holds_pm_header {
        return Err(GovernanceError::MissingPmHeaderRatifier);
    }
    if !pair_holds_pm_pair {
        return Err(GovernanceError::MissingPmPairRatifier);
    }
    if header_team == pair_team {
        return Err(GovernanceError::SameTeamBilateralCollision);
    }
    if new_version == 0 {
        return Err(GovernanceError::ZeroLawVersion);
    }
    if let Some(prev) = prior_version {
        if new_version <= prev {
            return Err(GovernanceError::NonMonotonicLawVersion);
        }
    }
    Ok(new_version)
}

/// Verified `teamwork_runs` transition (`N10`): once `Completed` or `Halted`, a late writer
/// cannot reopen the run back to `Planned`, `Running`, or `Verifying`.
pub fn validate_teamwork_run_transition(
    prior_state: Option<TeamworkRunState>,
    next_state: TeamworkRunState,
) -> (res: Result<TeamworkRunState, GovernanceError>)
    ensures
        (prior_state == Some(TeamworkRunState::Completed)
            || prior_state == Some(TeamworkRunState::Halted))
            ==> res == Err(GovernanceError::RunAlreadyTerminal),
        (prior_state != Some(TeamworkRunState::Completed)
            && prior_state != Some(TeamworkRunState::Halted))
            ==> res == Ok(next_state),
{
    if let Some(prev) = prior_state {
        if prev == TeamworkRunState::Completed || prev == TeamworkRunState::Halted {
            return Err(GovernanceError::RunAlreadyTerminal);
        }
    }
    Ok(next_state)
}

} // verus!
