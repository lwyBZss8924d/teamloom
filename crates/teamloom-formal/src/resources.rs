//! A cleaner needs a negative answer from every non-terminal reference.
use crate::kanban_cas::KanbanCardState;
use vstd::prelude::*;

verus! {

/// A conflicting reference prevents cleaning until its card finishes.
pub fn blocks_cleanup(state: KanbanCardState, overlaps: bool) -> (blocked: bool)
    ensures
        blocked == (overlaps && state != KanbanCardState::Done && state != KanbanCardState::Canceled),
{
    match state {
        KanbanCardState::Done | KanbanCardState::Canceled => false,
        _ => overlaps,
    }
}

/// Non-vacuity: even a stalled owner retains its references, an unrelated item is available.
pub fn witness_cleanup() -> (out: (bool, bool, bool))
    ensures out == (true, false, false),
{
    (
        blocks_cleanup(KanbanCardState::Blocked, true),
        blocks_cleanup(KanbanCardState::Active, false),
        blocks_cleanup(KanbanCardState::Done, true),
    )
}

} // verus!
