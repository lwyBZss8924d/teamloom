//! Programmatic Code-Mode Rust SDK (`pm_scrum`, `dynamic_teamwork`, `durable_step`).
//!
//! Enables PM orchestrator threads to run crash-resilient, replay-safe Map-Reduce teamwork
//! workflows across multi-host AI Engineer daemon seats without per-card micromanagement tax.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use teamloom_formal::durable::WaitPolicy;
use teamloom_formal::journal::JournalLookup;

use crate::error::TeamLoomError;
use crate::store::{DurableTaskRecord, PrCircuitRecord, SendA2aRequest, TeamLoomStore};

/// Execute a deterministic side-effecting step once per `(task_id, call_key)`, returning cached
/// output on crash/handoff replay and rejecting divergent arguments (`lookup_replay_journal`).
pub fn durable_step<T, F>(
    store: &TeamLoomStore,
    task_id: &str,
    call_key: &str,
    args_json: &serde_json::Value,
    now_ms: u64,
    step_fn: F,
) -> Result<T, TeamLoomError>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Result<T, TeamLoomError>,
{
    let (lookup, cached) = store.lookup_journal_entry(task_id, call_key, args_json)?;
    if lookup == JournalLookup::HitCached {
        if let Some(val) = cached {
            return serde_json::from_value(val)
                .map_err(|e| TeamLoomError::Storage(format!("journal deserialize error: {e}")));
        }
    }
    let fresh = step_fn()?;
    let val = serde_json::to_value(&fresh)
        .map_err(|e| TeamLoomError::Storage(format!("journal serialize error: {e}")))?;
    store.commit_journal_entry(task_id, call_key, args_json, &val, now_ms)?;
    Ok(fresh)
}

/// Summary of an automated `/pm-scrum` `pm_scrum(...)` circuit governance pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrumCycleReport {
    /// Scope evaluated.
    pub scope: String,
    /// PR numbers currently ready for protected merge (`check_request_merge_permit` passed).
    pub merge_ready_prs: Vec<u32>,
    /// PR numbers tripped on `TrippedGateLoop` awaiting `pm-pair` Judge decision or `abandon`.
    pub tripped_prs: Vec<u32>,
    /// PR numbers still open or remediating within `max_objections`.
    pub active_prs: Vec<u32>,
}

/// Run a `/pm-scrum` governance evaluation over tracked PR circuits without blocking unrelated lanes.
pub fn pm_scrum(
    store: &TeamLoomStore,
    scope: &str,
    pm_header_team: &str,
    now_ms: u64,
) -> Result<ScrumCycleReport, TeamLoomError> {
    let circuits: Vec<PrCircuitRecord> = store.list_pr_circuits()?;
    let mut merge_ready_prs = Vec::new();
    let mut tripped_prs = Vec::new();
    let mut active_prs = Vec::new();

    for c in circuits {
        match c.status.as_str() {
            "merged" | "abandoned" => {}
            "tripped_gate_loop" => tripped_prs.push(c.pr_number),
            _ => {
                if store
                    .check_merge_readiness(c.pr_number, Some(pm_header_team), false, now_ms)
                    .is_ok()
                {
                    merge_ready_prs.push(c.pr_number);
                } else {
                    active_prs.push(c.pr_number);
                }
            }
        }
    }
    Ok(ScrumCycleReport {
        scope: scope.to_string(),
        merge_ready_prs,
        tripped_prs,
        active_prs,
    })
}

/// Single business-domain lane inside a `DynamicTeamworkPlan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamworkLaneSpec {
    /// Lane key (e.g. `"backend-workflows"`).
    pub lane_id: String,
    /// Target daemon seat owning the whole deliverable SDLC.
    pub target_team: String,
    /// English dispatch subject.
    pub subject: String,
    /// English whole-package SDLC brief.
    pub brief_en: String,
}

/// Map-Reduce swarm orchestration specification for `/dynamic-teamwork`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicTeamworkPlan {
    /// Unique orchestration run & durable task ID.
    pub run_id: String,
    /// Sprint or product scope.
    pub scope: String,
    /// Active `pm-header` seat dispatching the map phase.
    pub pm_header_team: String,
    /// Parallel whole-deliverable lanes to dispatch and park on (`WaitPolicy::All`).
    pub lanes: Vec<TeamworkLaneSpec>,
    /// Optional reduce checkpoint deadline in UTC ms.
    pub deadline_ms: Option<u64>,
}

/// Dispatch all whole-deliverable lanes idempotently over Duplex A2A and park the durable run task
/// on completion signals (`WaitPolicy::All` — zero shell polling!).
pub fn dynamic_teamwork(
    store: &TeamLoomStore,
    plan: &DynamicTeamworkPlan,
    now_ms: u64,
) -> Result<(Vec<String>, DurableTaskRecord), TeamLoomError> {
    let spec_val =
        serde_json::to_value(plan).map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
    store.upsert_teamwork_run(
        &plan.run_id,
        &plan.scope,
        "map_reduce",
        "running",
        &spec_val,
        now_ms,
    )?;
    store.create_durable_task(&plan.run_id, &plan.pm_header_team, 3, now_ms)?;

    let mut msg_ids = Vec::with_capacity(plan.lanes.len());
    let mut wait_signals = Vec::with_capacity(plan.lanes.len());

    for lane in &plan.lanes {
        let idem_key = format!("{}:{}", plan.run_id, lane.lane_id);
        let call_args = serde_json::json!({
            "lane_id": lane.lane_id,
            "target_team": lane.target_team,
            "subject": lane.subject,
        });
        let msg_id = durable_step(
            store,
            &plan.run_id,
            &format!("dispatch.{}", lane.lane_id),
            &call_args,
            now_ms,
            || {
                let rec = store.send_a2a(
                    SendA2aRequest {
                        from_team: plan.pm_header_team.clone(),
                        to_team: Some(lane.target_team.clone()),
                        to_role_seat: None,
                        kind: "dispatch".to_string(),
                        in_reply_to: None,
                        idempotency_key: Some(idem_key),
                        subject: lane.subject.clone(),
                        body_en: lane.brief_en.clone(),
                        attachments: Vec::new(),
                        ttl_ms: 86_400_000,
                        request_wake: true,
                    },
                    now_ms,
                )?;
                Ok(rec.msg_id)
            },
        )?;
        msg_ids.push(msg_id);
        wait_signals.push(("lane_done".to_string(), lane.lane_id.clone()));
    }

    if !wait_signals.is_empty() && store.are_signals_consumed(&plan.run_id, &wait_signals)? {
        let existing = store.create_durable_task(&plan.run_id, &plan.pm_header_team, 3, now_ms)?;
        return Ok((msg_ids, existing));
    }

    let parked = store.park_durable_task(
        &plan.run_id,
        WaitPolicy::All,
        wait_signals,
        plan.deadline_ms,
        now_ms,
    )?;
    Ok((msg_ids, parked))
}
