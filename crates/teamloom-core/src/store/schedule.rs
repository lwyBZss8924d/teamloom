//! Read-only Symphony offers. Claims recompute the same admission decision in their transaction.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use teamloom_formal::kanban_cas::KanbanCardState;
use teamloom_formal::planning::{pool_matches, reserves_capacity, satisfied};
use teamloom_formal::symphony::{
    check_dispatch_eligibility, pool_for_phase, CapacityCeilings, OccupancySnapshot, ProjectMode,
    SymphonyError, SymphonyIssueState, SymphonyPhase, SymphonyStage,
};
use teamloom_symphony::{KanbanSprint, SymphonyPoolSpec, SymphonyWorkItem};

use super::{format_symphony_phase, TeamLoomStore};
use crate::TeamLoomError;

/// Configured quota plus both settled and currently reserved usage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolCapacity {
    /// Operator configuration. `used_ms` counts settled time only.
    #[serde(flatten)]
    pub pool: SymphonyPoolSpec,
    /// Concurrent claims, including uncertain leases pending recovery.
    pub reserved: u32,
    /// Maximum concurrent claims.
    pub slots: u32,
    /// Time on open leases, including uncertain ones.
    pub running_ms: u64,
    /// Remaining time, saturating at zero.
    pub remaining_ms: u64,
}

/// One issue at its current effective phase. This is a preview, not a reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// Work item key.
    pub issue_id: String,
    /// Version observed by the planner.
    pub version: u64,
    /// Effective PR or operation phase.
    pub phase: String,
    /// Pool owning the phase.
    pub pool_num: u32,
    /// Empty iff the issue is currently claimable.
    pub blockers: Vec<String>,
}

/// Cross-sprint progress observation at the sprint's latest CAS update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SprintProgress {
    /// Sprint identifier.
    pub scope: String,
    /// Snapshot time in UTC milliseconds.
    pub updated_ms: u64,
    /// Non-canceled cards.
    pub total: usize,
    /// Done cards.
    pub done: usize,
    /// Estimated scope. Absent if any live card is unestimated.
    pub points: Option<u64>,
    /// Estimated points delivered, using the same denominator as `points`.
    pub done_points: Option<u64>,
}

/// Shared observability projection for CLI, HTTP and the human dashboard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    /// Quota state in pool number order.
    pub pools: Vec<PoolCapacity>,
    /// Non-terminal work in stable issue-key order.
    pub offers: Vec<Offer>,
    /// First currently eligible offer, or null if none.
    pub next: Option<Offer>,
    /// Sprint snapshots ordered by last update, then scope.
    pub trend: Vec<SprintProgress>,
}

fn progress(sprint: &KanbanSprint) -> SprintProgress {
    let live = sprint
        .cards
        .values()
        .filter(|c| c.state != KanbanCardState::Canceled);
    let done = live.clone().filter(|c| c.state == KanbanCardState::Done);
    let points = live
        .clone()
        .map(|c| c.points.map(u64::from))
        .sum::<Option<u64>>();
    SprintProgress {
        scope: sprint.scope.clone(),
        updated_ms: sprint.updated_ms,
        total: live.count(),
        done: done.clone().count(),
        done_points: points.map(|_| done.filter_map(|c| c.points.map(u64::from)).sum()),
        points,
    }
}

/// Compute the least fixed point. Cycles cannot bootstrap themselves, and invalidation
/// retracts eligibility even when an intermediate issue still carries its acceptance.
fn dependency_index(
    items: &[(SymphonyWorkItem, SymphonyIssueState)],
    sprints: &[KanbanSprint],
) -> BTreeMap<String, bool> {
    let mut ready = BTreeMap::new();
    for sprint in sprints {
        for card in sprint.cards.values() {
            ready.insert(
                format!("{}/{}", sprint.scope, card.card_id),
                satisfied(None, Some(card.state)),
            );
        }
    }
    let mut pending = Vec::new();
    for (item, state) in items {
        ready.insert(item.issue_id.clone(), false);
        if satisfied(Some((state.stage, state.accepted)), None) {
            pending.push(item);
        }
    }
    loop {
        let before = pending.len();
        pending.retain(|item| {
            if item
                .dependencies
                .iter()
                .all(|key| ready.get(key) == Some(&true))
            {
                ready.insert(item.issue_id.clone(), true);
                false
            } else {
                true
            }
        });
        if before == pending.len() {
            return ready;
        }
    }
}

pub(super) struct Schedule {
    pub(super) items: Vec<(SymphonyWorkItem, SymphonyIssueState)>,
    pools: BTreeMap<u32, PoolCapacity>,
    dependencies: BTreeMap<String, bool>,
    occupancy: OccupancySnapshot,
    mode: ProjectMode,
    ceilings: CapacityCeilings,
}

fn target(state: &SymphonyIssueState) -> u32 {
    pool_for_phase(state.builder_pool, state.review_pool, state.phase)
}

impl Schedule {
    pub(super) fn load(
        conn: &Connection,
        mode: ProjectMode,
        ceilings: CapacityCeilings,
        sprints: &[KanbanSprint],
        now_ms: u64,
    ) -> Result<Self, TeamLoomError> {
        let mut stmt = conn.prepare(
            "SELECT pool_num, pool_id, is_review_pool, used_ms, budget_cap_ms FROM symphony_pools",
        )?;
        let mut pools = stmt
            .query_map([], |row| {
                let pool = SymphonyPoolSpec {
                    pool_num: row.get(0)?,
                    pool_id: row.get(1)?,
                    is_review_pool: row.get(2)?,
                    used_ms: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(u64::MAX),
                    budget_cap_ms: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                };
                Ok((
                    pool.pool_num,
                    PoolCapacity {
                        remaining_ms: pool.budget_cap_ms.saturating_sub(pool.used_ms),
                        pool,
                        slots: ceilings.active_per_pool,
                        reserved: 0,
                        running_ms: 0,
                    },
                ))
            })?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let mut occupancy = OccupancySnapshot {
            pool_active: 0,
            total_active: 0,
            open_trees: 0,
            final_check_wip: 0,
            merge_active: 0,
            lab_active: 0,
            pool_used_ms: 0,
            pool_cap_ms: 0,
            unresolved_dependencies: 0,
        };
        let mut items = Vec::new();
        for item in TeamLoomStore::load_all_symphony_issues_tx(conn)? {
            let linked = TeamLoomStore::issue_circuit_tx(conn, &item)?;
            let state = item.to_formal(linked);
            if reserves_capacity(state.stage) {
                occupancy.total_active = occupancy.total_active.saturating_add(1);
                occupancy.open_trees = occupancy.total_active;
                if !matches!(state.phase, SymphonyPhase::Prepare | SymphonyPhase::Join) {
                    occupancy.final_check_wip = occupancy.final_check_wip.saturating_add(1);
                }
                if state.phase == SymphonyPhase::Merge {
                    occupancy.merge_active = occupancy.merge_active.saturating_add(1);
                }
                if state.phase == SymphonyPhase::Lab {
                    occupancy.lab_active = occupancy.lab_active.saturating_add(1);
                }
                if let Some(cap) = pools.get_mut(&target(&state)) {
                    let elapsed = now_ms.saturating_sub(item.claimed_at_ms.unwrap_or(now_ms));
                    cap.reserved = cap.reserved.saturating_add(1);
                    cap.running_ms = cap.running_ms.saturating_add(elapsed);
                    cap.remaining_ms = cap.remaining_ms.saturating_sub(elapsed);
                }
            }
            items.push((item, state));
        }
        let dependencies = dependency_index(&items, sprints);
        Ok(Self {
            items,
            pools,
            dependencies,
            occupancy,
            mode,
            ceilings,
        })
    }

    pub(super) fn evaluate(
        &self,
        item: &SymphonyWorkItem,
        state: SymphonyIssueState,
    ) -> (Offer, Result<(), SymphonyError>) {
        let pool_num = target(&state);
        let mut blockers = Vec::new();
        for key in &item.dependencies {
            let reason = match self.dependencies.get(key) {
                Some(true) => continue,
                Some(false) => "pending",
                None => "missing",
            };
            blockers.push(format!("dependency:{key}:{reason}"));
        }
        let pool = self.pools.get(&pool_num);
        let mut occ = self.occupancy;
        occ.unresolved_dependencies = u32::try_from(blockers.len()).unwrap_or(u32::MAX);
        if let Some(cap) = pool {
            occ.pool_active = cap.reserved;
            occ.pool_used_ms = cap.pool.used_ms.saturating_add(cap.running_ms);
            occ.pool_cap_ms = cap.pool.budget_cap_ms;
        }
        let result = if pool_matches(state.phase, pool.map(|c| c.pool.is_review_pool)) {
            check_dispatch_eligibility(self.mode, state, self.ceilings, occ).map(|_| ())
        } else {
            Err(SymphonyError::PoolUnavailable)
        };
        if let Err(reason) = result {
            if reason != SymphonyError::UnresolvedDependencies {
                blockers.push(format!("{reason:?}"));
            }
        }
        (
            Offer {
                issue_id: item.issue_id.clone(),
                version: item.version,
                phase: format_symphony_phase(state.phase).to_string(),
                pool_num,
                blockers,
            },
            result,
        )
    }

    pub(super) fn view(&self, sprints: &[KanbanSprint]) -> ScheduleView {
        let offers: Vec<_> = self
            .items
            .iter()
            .filter(|(_, state)| {
                !matches!(
                    state.stage,
                    SymphonyStage::Accepted | SymphonyStage::Canceled
                )
            })
            .map(|(item, state)| self.evaluate(item, *state).0)
            .collect();
        let mut trend: Vec<_> = sprints.iter().map(progress).collect();
        trend.sort_by_key(|s| s.updated_ms);
        ScheduleView {
            pools: self.pools.values().cloned().collect(),
            next: offers.iter().find(|o| o.blockers.is_empty()).cloned(),
            offers,
            trend,
        }
    }
}
