//! Terminal relay. Screen parsing, I/O and the transaction that persists this decision are trusted.

use crate::seat_handoff::SeatState;
use vstd::prelude::*;

verus! {

/// A live operator-pinned route is mandatory even if its pane appears empty.
pub fn route_ready(bound: bool, unique_pane: bool, state: SeatState) -> (ok: bool)
    ensures
        ok == (bound && unique_pane && (state == SeatState::Idle || state == SeatState::Active)),
{
    bound && unique_pane && (state == SeatState::Idle || state == SeatState::Active)
}

/// The latest prompt must match in full (empty before typing, exact echo before Enter).
pub fn safe_prompt(matches_tail: bool, blocked: bool) -> (ok: bool)
    ensures
        ok == (matches_tail && !blocked),
{
    matches_tail && !blocked
}

/// An exact message wake takes precedence over a stream restart.
#[derive(Structural, Copy, Clone, Debug, PartialEq, Eq)]
pub enum WakeAction {
    Defer,
    Notify,
    Resume,
}

/// A retry is charged before any keystrokes, and a persistent error is consumed at most once
/// until a clean, non-error prompt re-arms the latch. The lifetime limit never resets.
pub fn step_relay(
    ready: bool,
    pending: bool,
    dropped: bool,
    latched: bool,
    attempts: u32,
    restart_limit: u32,
) -> (out: (WakeAction, u32, bool))
    ensures
        (out.0 == WakeAction::Notify) == (ready && pending),
        (out.0 == WakeAction::Resume) == (
            ready && !pending && dropped && !latched && attempts < restart_limit
        ),
        !ready ==> out.0 == WakeAction::Defer,
        out.0 == WakeAction::Resume ==> out.1 == attempts + 1 && out.1 <= restart_limit,
        out.0 != WakeAction::Resume ==> out.1 == attempts,
        out.2 == (if ready { dropped } else { latched }),
{
    if !ready {
        return (WakeAction::Defer, attempts, latched);
    }
    if pending {
        return (WakeAction::Notify, attempts, dropped);
    }
    if dropped && !latched && attempts < restart_limit {
        return (WakeAction::Resume, attempts + 1, true);
    }
    (WakeAction::Defer, attempts, dropped)
}

/// Concrete positive, negative and exhausted cases, checked against the executable transitions.
#[cfg(verus_only)]
fn witness_relay() {
    let eligible = route_ready(true, true, SeatState::Active);
    let empty = safe_prompt(true, false);
    let draft = safe_prompt(false, false);
    let notify = step_relay(eligible && empty, true, false, false, 0, 0);
    let skip = step_relay(eligible && draft, true, false, false, 0, 0);
    let wake = step_relay(eligible && empty, false, true, false, 0, 1);
    let exhausted = step_relay(eligible && empty, false, true, false, wake.1, 1);
    assert(notify.0 == WakeAction::Notify);
    assert(skip.0 == WakeAction::Defer);
    assert(wake.0 == WakeAction::Resume && wake.1 == 1 && wake.2);
    assert(exhausted.0 == WakeAction::Defer);
}

} // verus!
