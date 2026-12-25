//! Formally verified Durable Task, Typed Signal, Early-Signal Buffering, Single-Use Keys,
//! and `restart_limit` Fault-Breaker State Machine (`@earendil-works/pi-durable` synthesis).
//!
//! Covers safety property `T10` and conformance obligations `I1` and `I2`.
//! Every exported function has a **total** input domain (`requires`-free) so unverified callers
//! cannot trigger vacuous behavior via out-of-range counts.

#![allow(clippy::match_like_matches_macro)]

use vstd::prelude::*;

verus! {

/// Lifecycle state of a durable orchestrated task.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum DurableStatus {
    Runnable,
    Running,
    Sleeping,
    Terminal,
    Faulted,
    Aborted,
}

/// Lifecycle state of a single `(task_id, signal_name, signal_key)` slot.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SignalSlotState {
    Absent,
    Available,
    Consumed,
    Expired,
}

/// Wait policy when parking a durable task on one or more signals.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum WaitPolicy {
    Any,
    All,
}

/// Canonical outcome of delivering an external typed signal (`I1`, `I2`, `pi-durable §3.2`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum SignalDeliveryOutcome {
    Delivered,
    Duplicate,
    ConflictPayloadMismatch,
    InvalidSignal,
    Closed,
    NotFound,
}

/// Reason a parked durable task became `Runnable` again.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum WakeKind {
    StillSleeping,
    EarlySignal,
    LiveSignal,
    DeadlineExpired,
}

/// Refusal reasons when parking a durable task.
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub enum ParkError {
    TaskClosed,
    EmptyWaitCondition,
    SignalKeyAlreadyConsumed,
    InvalidSignalCounts,
}

/// Spec predicate: task is in a closed terminal state (`Terminal | Faulted | Aborted`).
pub open spec fn is_closed_task_spec(status: DurableStatus) -> bool {
    match status {
        DurableStatus::Terminal | DurableStatus::Faulted | DurableStatus::Aborted => true,
        _ => false,
    }
}

fn is_closed_task_exec(status: DurableStatus) -> (closed: bool)
    ensures
        closed == is_closed_task_spec(status),
{
    match status {
        DurableStatus::Terminal | DurableStatus::Faulted | DurableStatus::Aborted => true,
        _ => false,
    }
}

/// Total (`requires`-free) verified park transition on signal slots:
/// - Rejects `available_count > total_signals` (`InvalidSignalCounts`), closed tasks (`TaskClosed`),
///   empty wait specs (`EmptyWaitCondition`), and any already-`Consumed`/`Expired` signal key.
/// - Immediately wakes (`Runnable`, `WakeKind::EarlySignal`) if early-arrived `Available` signals
///   already satisfy `policy` (`I1`), otherwise transitions to `Sleeping` and resets `restarts = 0`.
pub fn step_park_task(
    current_status: DurableStatus,
    total_signals: u32,
    available_count: u32,
    any_consumed_or_expired: bool,
    has_deadline: bool,
    policy: WaitPolicy,
) -> (res: Result<(DurableStatus, WakeKind, u32), ParkError>)
    ensures
        available_count > total_signals ==> res == Err(ParkError::InvalidSignalCounts),
        (available_count <= total_signals && is_closed_task_spec(current_status))
            ==> res == Err(ParkError::TaskClosed),
        (available_count <= total_signals
            && !is_closed_task_spec(current_status)
            && total_signals == 0
            && !has_deadline)
            ==> res == Err(ParkError::EmptyWaitCondition),
        (available_count <= total_signals
            && !is_closed_task_spec(current_status)
            && (total_signals > 0 || has_deadline)
            && any_consumed_or_expired)
            ==> res == Err(ParkError::SignalKeyAlreadyConsumed),
        (res is Ok
            && total_signals > 0
            && ((policy == WaitPolicy::Any && available_count > 0)
                || (policy == WaitPolicy::All && available_count == total_signals)))
            ==> (res->Ok_0 == (DurableStatus::Runnable, WakeKind::EarlySignal, 0u32)),
        (res is Ok
            && !(total_signals > 0
                && ((policy == WaitPolicy::Any && available_count > 0)
                    || (policy == WaitPolicy::All && available_count == total_signals))))
            ==> (res->Ok_0 == (DurableStatus::Sleeping, WakeKind::StillSleeping, 0u32)),
{
    if available_count > total_signals {
        return Err(ParkError::InvalidSignalCounts);
    }
    if is_closed_task_exec(current_status) {
        return Err(ParkError::TaskClosed);
    }
    if total_signals == 0 && !has_deadline {
        return Err(ParkError::EmptyWaitCondition);
    }
    if any_consumed_or_expired {
        return Err(ParkError::SignalKeyAlreadyConsumed);
    }
    let satisfied = total_signals > 0
        && match policy {
            WaitPolicy::Any => available_count > 0,
            WaitPolicy::All => available_count == total_signals,
        };
    if satisfied {
        Ok((DurableStatus::Runnable, WakeKind::EarlySignal, 0))
    } else {
        Ok((DurableStatus::Sleeping, WakeKind::StillSleeping, 0))
    }
}

/// Input bundle for delivering an external typed signal (`T10`, `I1`, `I2`).
#[derive(Structural, Copy, Clone, PartialEq, Eq, Debug)]
pub struct SignalDeliveryInput {
    pub task_exists: bool,
    pub task_status: DurableStatus,
    pub slot_state: SignalSlotState,
    pub existing_value_hash: Option<u64>,
    pub incoming_value_hash: u64,
    pub signal_valid: bool,
    pub waiting_on_this_signal: bool,
    pub until_ms: Option<u64>,
    pub now_ms: u64,
    pub policy: WaitPolicy,
    pub available_after_insert: u32,
    pub total_wait_signals: u32,
}

/// Total (`requires`-free) verified signal delivery transition (`T10`, `I1`, `I2`, `pi-durable §3.2`).
pub fn step_deliver_signal(
    inp: SignalDeliveryInput,
) -> (out: (SignalDeliveryOutcome, DurableStatus, SignalSlotState, WakeKind))
    ensures
        (!inp.signal_valid
            || (inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals))
            ==> out.0 == SignalDeliveryOutcome::InvalidSignal,
        (inp.signal_valid
            && !(inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals)
            && !inp.task_exists)
            ==> out.0 == SignalDeliveryOutcome::NotFound,
        (inp.signal_valid
            && !(inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals)
            && inp.task_exists
            && is_closed_task_spec(inp.task_status))
            ==> out.0 == SignalDeliveryOutcome::Closed,
        (inp.signal_valid
            && !(inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals)
            && inp.task_exists
            && !is_closed_task_spec(inp.task_status)
            && (inp.slot_state == SignalSlotState::Available
                || inp.slot_state == SignalSlotState::Consumed)
            && inp.existing_value_hash == Some(inp.incoming_value_hash))
            ==> out.0 == SignalDeliveryOutcome::Duplicate,
        (inp.signal_valid
            && !(inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals)
            && inp.task_exists
            && !is_closed_task_spec(inp.task_status)
            && (inp.slot_state == SignalSlotState::Available
                || inp.slot_state == SignalSlotState::Consumed)
            && inp.existing_value_hash is Some
            && inp.existing_value_hash->Some_0 != inp.incoming_value_hash)
            ==> out.0 == SignalDeliveryOutcome::ConflictPayloadMismatch,
{
    if !inp.signal_valid
        || (inp.total_wait_signals > 0 && inp.available_after_insert > inp.total_wait_signals)
    {
        return (
            SignalDeliveryOutcome::InvalidSignal,
            inp.task_status,
            inp.slot_state,
            WakeKind::StillSleeping,
        );
    }
    if !inp.task_exists {
        return (
            SignalDeliveryOutcome::NotFound,
            inp.task_status,
            inp.slot_state,
            WakeKind::StillSleeping,
        );
    }
    if is_closed_task_exec(inp.task_status) || inp.slot_state == SignalSlotState::Expired {
        return (
            SignalDeliveryOutcome::Closed,
            inp.task_status,
            inp.slot_state,
            WakeKind::StillSleeping,
        );
    }
    if inp.slot_state == SignalSlotState::Available || inp.slot_state == SignalSlotState::Consumed
    {
        if let Some(prev_h) = inp.existing_value_hash {
            if prev_h != inp.incoming_value_hash {
                return (
                    SignalDeliveryOutcome::ConflictPayloadMismatch,
                    inp.task_status,
                    inp.slot_state,
                    WakeKind::StillSleeping,
                );
            }
        }
        return (
            SignalDeliveryOutcome::Duplicate,
            inp.task_status,
            inp.slot_state,
            WakeKind::StillSleeping,
        );
    }

    if inp.task_status == DurableStatus::Sleeping && inp.waiting_on_this_signal {
        if let Some(deadline) = inp.until_ms {
            if inp.now_ms >= deadline {
                return (
                    SignalDeliveryOutcome::Closed,
                    DurableStatus::Runnable,
                    SignalSlotState::Expired,
                    WakeKind::DeadlineExpired,
                );
            }
        }
        let ready = inp.total_wait_signals > 0
            && match inp.policy {
                WaitPolicy::Any => inp.available_after_insert > 0,
                WaitPolicy::All => inp.available_after_insert == inp.total_wait_signals,
            };
        if ready {
            return (
                SignalDeliveryOutcome::Delivered,
                DurableStatus::Runnable,
                SignalSlotState::Consumed,
                WakeKind::LiveSignal,
            );
        }
    }

    (
        SignalDeliveryOutcome::Delivered,
        inp.task_status,
        SignalSlotState::Available,
        WakeKind::StillSleeping,
    )
}

/// Total (`requires`-free) verified crash/interruption `restart_limit` fault breaker.
pub fn step_record_restart(
    current_restarts: u32,
    restart_limit: u32,
) -> (out: (DurableStatus, u32))
    ensures
        current_restarts < u32::MAX ==> out.1 == current_restarts + 1,
        current_restarts == u32::MAX ==> out.1 == u32::MAX,
        (current_restarts == u32::MAX || current_restarts + 1 >= restart_limit)
            ==> out.0 == DurableStatus::Faulted,
        (current_restarts < u32::MAX && current_restarts + 1 < restart_limit)
            ==> out.0 == DurableStatus::Runnable,
{
    match current_restarts.checked_add(1) {
        None => (DurableStatus::Faulted, u32::MAX),
        Some(next) => {
            if next >= restart_limit {
                (DurableStatus::Faulted, next)
            } else {
                (DurableStatus::Runnable, next)
            }
        }
    }
}

} // verus!
