//! Admission rules shared by Symphony previews, lease acquisition and explicit swarm launches.

use crate::kanban_cas::KanbanCardState;
use crate::symphony::{SymphonyPhase, SymphonyStage};
use vstd::prelude::*;

verus! {

/// A dependency can name either an accepted work item or a completed sprint card.
pub fn satisfied(
    issue: Option<(SymphonyStage, bool)>,
    card: Option<KanbanCardState>,
) -> (ok: bool)
    ensures
        ok == ((issue == Some((SymphonyStage::Accepted, true)) && card is None)
            || (issue is None && card == Some(KanbanCardState::Done))),
{
    match (issue, card) {
        (Some((stage, credit)), None) => stage == SymphonyStage::Accepted && credit,
        (None, Some(state)) => state == KanbanCardState::Done,
        _ => false,
    }
}

/// A timeout fences the lease but does not free a worker before termination is confirmed.
pub fn reserves_capacity(stage: SymphonyStage) -> (held: bool)
    ensures held == (stage == SymphonyStage::Active || stage == SymphonyStage::Uncertain),
{
    stage == SymphonyStage::Active || stage == SymphonyStage::Uncertain
}

/// A missing pool never grants implicit capacity. Final phases need an independent review pool.
pub fn pool_matches(phase: SymphonyPhase, review_pool: Option<bool>) -> (ok: bool)
    ensures ok == (review_pool == Some(crate::symphony::is_final_phase_spec(phase))),
{
    let final_phase = phase != SymphonyPhase::Prepare && phase != SymphonyPhase::Join;
    review_pool == Some(final_phase)
}

/// Bound each launch batch and each physical host independently.
pub fn admits_lane(previous_on_host: usize, max_parallel: usize, duplicate_session: bool) -> (ok: bool)
    ensures
        ok == (previous_on_host < 64 && 0 < max_parallel <= 64 && !duplicate_session),
{
    previous_on_host < 64 && max_parallel > 0 && max_parallel <= 64 && !duplicate_session
}

/// A lane may run only when all upstream lanes succeeded and a slot is available.
pub fn lane_ready(
    parents: usize,
    succeeded: usize,
    running: usize,
    slots: usize,
) -> (ok: bool)
    ensures
        ok == (parents == succeeded && running < slots && slots <= 64),
        ok ==> running + 1 <= 64,
{
    parents == succeeded && running < slots && slots <= 64
}

#[cfg(verus_only)]
fn witness_plan_capacity_and_join() {
    let credited = satisfied(Some((SymphonyStage::Accepted, true)), None);
    let done = satisfied(None, Some(KanbanCardState::Done));
    let held = reserves_capacity(SymphonyStage::Uncertain);
    let pool = pool_matches(SymphonyPhase::Review, Some(true));
    let last = admits_lane(63, 64, false);
    let duplicate = admits_lane(0, 64, true);
    let open = lane_ready(2, 2, 63, 64);
    let blocked = lane_ready(2, 1, 0, 64);
    assert(credited && done && held && pool && last && !duplicate && open && !blocked);
}

} // verus!
