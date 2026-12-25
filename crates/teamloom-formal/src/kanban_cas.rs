//! Formally verified Scrum Kanban Compare-And-Set (CAS) Ledger and Card Hygiene (`LAW-03`).
//!
//! Guarantees linearizable sprint version monotonic increments (`seq + 1`), field hygiene
//! (`Blocked` vs `Done` fields), and bounded card progress totals (`done <= active <= total`).

use vstd::prelude::*;

verus! {

/// Canonical Scrum Kanban card states.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum KanbanCardState {
    Backlog,
    Todo,
    Active,
    Review,
    Blocked,
    Done,
    Canceled,
}

/// Refusal reasons on Kanban compare-and-set updates.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum KanbanCasError {
    VersionConflict,
    EmptyInitialSprint,
    SequenceOverflow,
}

/// Sanitized optional field flags on a Kanban card after state transition.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct CardFieldFlags {
    pub keep_blocker: bool,
    pub keep_or_stamp_done_at: bool,
}

/// Aggregated sprint card counts.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct SprintProgressCounts {
    pub total_non_canceled: usize,
    pub done_count: usize,
}

/// Verified compare-and-set sequence transition (`LAW-03`, `I11`).
pub fn step_kanban_cas(
    current_seq: u64,
    expected_version: Option<u64>,
    card_count_after_merge: usize,
) -> (res: Result<u64, KanbanCasError>)
    ensures
        (expected_version is Some && expected_version->Some_0 != current_seq)
            ==> res == Err(KanbanCasError::VersionConflict),
        ( (expected_version is None || expected_version == Some(current_seq))
            && card_count_after_merge == 0 )
            ==> res == Err(KanbanCasError::EmptyInitialSprint),
        res is Ok ==> (
            (expected_version is None || expected_version == Some(current_seq))
            && card_count_after_merge > 0
            && res->Ok_0 == current_seq + 1
        ),
{
    if let Some(exp) = expected_version {
        if exp != current_seq {
            return Err(KanbanCasError::VersionConflict);
        }
    }
    if card_count_after_merge == 0 {
        return Err(KanbanCasError::EmptyInitialSprint);
    }
    match current_seq.checked_add(1) {
        Some(next) => Ok(next),
        None => Err(KanbanCasError::SequenceOverflow),
    }
}

/// Verified Kanban card field sanitizer:
/// - Clears `blocker` whenever `state != Blocked`.
/// - Clears `done_at` whenever `state != Done`, and guarantees `done_at` is present when `state == Done`.
pub fn sanitize_kanban_card_flags(
    state: KanbanCardState,
    had_blocker: bool,
) -> (flags: CardFieldFlags)
    ensures
        state != KanbanCardState::Blocked ==> !flags.keep_blocker,
        state == KanbanCardState::Blocked ==> flags.keep_blocker == had_blocker,
        state == KanbanCardState::Done <==> flags.keep_or_stamp_done_at,
{
    CardFieldFlags {
        keep_blocker: state == KanbanCardState::Blocked && had_blocker,
        keep_or_stamp_done_at: state == KanbanCardState::Done,
    }
}

/// Verified loop counting `done` and `total_non_canceled` cards, proving
/// `done_count <= total_non_canceled <= states.len()`.
pub fn count_kanban_progress(states: &[KanbanCardState]) -> (counts: SprintProgressCounts)
    ensures
        counts.done_count <= counts.total_non_canceled,
        counts.total_non_canceled <= states@.len(),
{
    let mut total: usize = 0;
    let mut done: usize = 0;
    let mut i: usize = 0;
    while i < states.len()
        invariant
            0 <= i <= states.len(),
            done <= total,
            total <= i,
        decreases states.len() - i,
    {
        let st = states[i];
        if st != KanbanCardState::Canceled {
            total += 1;
            if st == KanbanCardState::Done {
                done += 1;
            }
        }
        i += 1;
    }
    SprintProgressCounts {
        total_non_canceled: total,
        done_count: done,
    }
}

} // verus!
