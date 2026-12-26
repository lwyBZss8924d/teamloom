//! Symphony pool scheduler, single-truth PR circuit phase view, and CAS Scrum Kanban operations.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use teamloom_formal::circuit::CircuitState;
use teamloom_formal::kanban_cas::{
    count_kanban_progress, sanitize_kanban_card_flags, step_kanban_cas, KanbanCardState,
    KanbanCasError,
};
use teamloom_formal::symphony::{
    check_dispatch_eligibility, derive_pr_symphony_phase, CapacityCeilings, OccupancySnapshot,
    ProjectMode, SymphonyError, SymphonyIssueState, SymphonyPhase, SymphonyStage,
};

/// Declarative execution pool specification (`builder` vs `review` pools).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymphonyPoolSpec {
    /// Numeric pool handle mapped into `teamloom-formal`.
    pub pool_num: u32,
    /// Human-readable pool identifier (e.g. `"builder-pool"`, `"verifier-pool"`).
    pub pool_id: String,
    /// Whether this pool executes independent verification/review phases.
    pub is_review_pool: bool,
    /// Time budget ceiling in milliseconds.
    pub budget_cap_ms: u64,
    /// Accumulated runtime in milliseconds.
    pub used_ms: u64,
}

/// Persisted Symphony work item unified with optional PR Circuit linkage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymphonyWorkItem {
    /// Unique work item identifier (e.g. `"EVO34-1"`).
    pub issue_id: String,
    /// Short summary title.
    pub title: String,
    /// True when backed by a GitHub pull request (`7`-phase view), false for an op (`4`-phase).
    pub is_pr_kind: bool,
    /// Optional linked pull request number whose `CircuitState` owns `Review/Ci/Merge` truth.
    pub linked_pr: Option<u32>,
    /// Stored work-item phase (`Prepare`, `Join`, `Lab`, `Accept`, or op `Review`).
    #[serde(with = "serde_symphony_phase")]
    pub stored_phase: SymphonyPhase,
    /// Claim lifecycle stage (`Backlog`, `Offered`, `Active`, `Uncertain`, `Accepted`, ...).
    #[serde(with = "serde_symphony_stage")]
    pub stage: SymphonyStage,
    /// Builder pool numeric ID.
    pub builder_pool: u32,
    /// Independent reviewer pool numeric ID.
    pub review_pool: u32,
    /// Story point weight awarded upon independent `Accept`.
    pub weight_points: u32,
    /// Monotonic compare-and-set version.
    pub version: u64,
    /// Active lease holder team name, if any.
    pub holder_team: Option<String>,
    /// Builder team that completed `Join`, used to enforce `builder != reviewer` at `Accept`.
    pub builder_actor_num: Option<u32>,
    /// Lease expiration epoch timestamp in milliseconds.
    pub lease_expires_ms: Option<u64>,
    /// Server-recorded claim start timestamp in milliseconds for wall-clock budget accounting.
    #[serde(default)]
    pub claimed_at_ms: Option<u64>,
    /// Upstream `issue_id` dependencies that must reach `Accepted` before dispatch.
    pub dependencies: Vec<String>,
    /// Whether points are currently credited.
    pub accepted: bool,
}

impl SymphonyWorkItem {
    /// Build the formal `SymphonyIssueState` using the single-truth PR circuit phase view.
    pub fn to_formal(&self, linked_circuit: Option<CircuitState>) -> SymphonyIssueState {
        let effective_phase = compute_effective_phase(self, linked_circuit);
        SymphonyIssueState {
            is_pr_kind: self.is_pr_kind,
            phase: effective_phase,
            stage: self.stage,
            builder_pool: self.builder_pool,
            review_pool: self.review_pool,
            weight_points: self.weight_points,
            version: self.version,
            lease_expires_ms: self.lease_expires_ms,
            accepted: self.accepted,
        }
    }
}

/// Compute the effective Symphony phase for `item`, projecting `Review`, `Ci`, and `Merge`
/// directly from `linked_circuit` when present so gates never exist in two places.
pub fn compute_effective_phase(
    item: &SymphonyWorkItem,
    linked_circuit: Option<CircuitState>,
) -> SymphonyPhase {
    if item.is_pr_kind {
        if let Some(circuit) = linked_circuit {
            return derive_pr_symphony_phase(item.stored_phase, circuit);
        }
    }
    item.stored_phase
}

/// Evaluate whether `item` is eligible to be offered/claimed under `teamloom_formal::symphony`.
pub fn evaluate_dispatch(
    mode: ProjectMode,
    item: &SymphonyWorkItem,
    linked_circuit: Option<CircuitState>,
    ceilings: CapacityCeilings,
    occupancy: OccupancySnapshot,
) -> Result<u32, SymphonyError> {
    let formal_issue = item.to_formal(linked_circuit);
    check_dispatch_eligibility(mode, formal_issue, ceilings, occupancy)
}

/// Canonical Scrum Kanban card stored in a sprint board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanCard {
    /// Card identifier (e.g. `"EVO34-1"`).
    pub card_id: String,
    /// Card title.
    pub title: String,
    /// Verified card lifecycle state.
    #[serde(with = "serde_kanban_state")]
    pub state: KanbanCardState,
    /// Owning team or lane name.
    pub owner_team: Option<String>,
    /// Linked pull request number, if any.
    pub pr_number: Option<u32>,
    /// Blocker reason (retained ONLY while `state == Blocked`).
    pub blocker: Option<String>,
    /// Completion UTC timestamp in ms (retained/stamped ONLY while `state == Done`).
    pub done_at_ms: Option<u64>,
    /// Optional story-point estimate for Scrum velocity tracking.
    #[serde(default)]
    pub points: Option<u32>,
    /// Optional concise delivery/verification summary shown in the Kanban viewer.
    #[serde(default)]
    pub result_summary: Option<String>,
    /// Cleanup exclusions. Pins accumulate until the card is done or canceled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_resources: Vec<String>,
    /// Optional evidence artifact locator.
    #[serde(default)]
    pub evidence_ref: Option<String>,
}

/// Compare-and-set Scrum Kanban sprint board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanSprint {
    /// Scope or sprint identifier (e.g. `"SPRINT-01"`).
    pub scope: String,
    /// Optional human-readable sprint title.
    #[serde(default)]
    pub sprint_name: Option<String>,
    /// Monotonic CAS version (`0` before first commit, `1..` thereafter).
    pub version: u64,
    /// Ordered map of cards in this sprint.
    pub cards: BTreeMap<String, KanbanCard>,
    /// Last update UTC timestamp in ms.
    pub updated_ms: u64,
}

/// Aggregated Kanban sprint progress metrics verified by `count_kanban_progress`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanSprintSummary {
    /// Current CAS sequence version.
    pub version: u64,
    /// Total cards including `Canceled`.
    pub total_cards: usize,
    /// Live (non-`Canceled`) cards.
    pub live_non_canceled: usize,
    /// Completed (`Done`) cards (`done <= live_non_canceled <= total_cards`).
    pub done_cards: usize,
}

/// Result of applying a batch of Kanban card updates under compare-and-set concurrency control.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanMutationResult {
    /// Updated sprint snapshot.
    pub sprint: KanbanSprint,
    /// Verified progress counts.
    pub summary: KanbanSprintSummary,
}

/// Apply one or more card upserts to `current` using Verus-verified `step_kanban_cas`,
/// `sanitize_kanban_card_flags`, and `count_kanban_progress`.
pub fn apply_kanban_mutation(
    current: Option<&KanbanSprint>,
    scope: &str,
    expected_version: Option<u64>,
    upserts: Vec<KanbanCard>,
    now_ms: u64,
) -> Result<KanbanMutationResult, KanbanCasError> {
    let current_seq = current.map_or(0, |s| s.version);
    let mut merged = current.map_or_else(BTreeMap::new, |s| s.cards.clone());

    for mut card in upserts {
        let flags = sanitize_kanban_card_flags(card.state, card.blocker.is_some());
        if !flags.keep_blocker {
            card.blocker = None;
        }
        if flags.keep_or_stamp_done_at {
            if card.done_at_ms.is_none() {
                card.done_at_ms = Some(now_ms);
            }
        } else {
            card.done_at_ms = None;
        }
        if let Some(previous) = merged.get(&card.card_id) {
            card.pinned_resources
                .extend(previous.pinned_resources.iter().cloned());
        }
        card.pinned_resources.sort();
        card.pinned_resources.dedup();
        merged.insert(card.card_id.clone(), card);
    }

    let next_seq = step_kanban_cas(current_seq, expected_version, merged.len())?;
    let states: Vec<KanbanCardState> = merged.values().map(|c| c.state).collect();
    let counts = count_kanban_progress(&states);

    let sprint = KanbanSprint {
        scope: scope.to_string(),
        sprint_name: current.and_then(|s| s.sprint_name.clone()),
        version: next_seq,
        cards: merged,
        updated_ms: now_ms,
    };
    let summary = KanbanSprintSummary {
        version: next_seq,
        total_cards: states.len(),
        live_non_canceled: counts.total_non_canceled,
        done_cards: counts.done_count,
    };
    Ok(KanbanMutationResult { sprint, summary })
}

mod serde_symphony_phase {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use teamloom_formal::symphony::SymphonyPhase;

    pub fn serialize<S: Serializer>(val: &SymphonyPhase, ser: S) -> Result<S::Ok, S::Error> {
        let s = match val {
            SymphonyPhase::Prepare => "prepare",
            SymphonyPhase::Join => "join",
            SymphonyPhase::Review => "review",
            SymphonyPhase::Ci => "ci",
            SymphonyPhase::Merge => "merge",
            SymphonyPhase::Lab => "lab",
            SymphonyPhase::Accept => "accept",
        };
        ser.serialize_str(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<SymphonyPhase, D::Error> {
        let raw = String::deserialize(de)?;
        match raw.as_str() {
            "prepare" => Ok(SymphonyPhase::Prepare),
            "join" => Ok(SymphonyPhase::Join),
            "review" => Ok(SymphonyPhase::Review),
            "ci" => Ok(SymphonyPhase::Ci),
            "merge" => Ok(SymphonyPhase::Merge),
            "lab" => Ok(SymphonyPhase::Lab),
            "accept" => Ok(SymphonyPhase::Accept),
            other => Err(de::Error::custom(format!(
                "unknown SymphonyPhase '{other}'"
            ))),
        }
    }
}

mod serde_symphony_stage {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use teamloom_formal::symphony::SymphonyStage;

    pub fn serialize<S: Serializer>(val: &SymphonyStage, ser: S) -> Result<S::Ok, S::Error> {
        let s = match val {
            SymphonyStage::Backlog => "backlog",
            SymphonyStage::Offered => "offered",
            SymphonyStage::Active => "active",
            SymphonyStage::Uncertain => "uncertain",
            SymphonyStage::Accepted => "accepted",
            SymphonyStage::Canceled => "canceled",
            SymphonyStage::Invalidated => "invalidated",
        };
        ser.serialize_str(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<SymphonyStage, D::Error> {
        let raw = String::deserialize(de)?;
        match raw.as_str() {
            "backlog" => Ok(SymphonyStage::Backlog),
            "offered" => Ok(SymphonyStage::Offered),
            "active" => Ok(SymphonyStage::Active),
            "uncertain" => Ok(SymphonyStage::Uncertain),
            "accepted" => Ok(SymphonyStage::Accepted),
            "canceled" => Ok(SymphonyStage::Canceled),
            "invalidated" => Ok(SymphonyStage::Invalidated),
            other => Err(de::Error::custom(format!(
                "unknown SymphonyStage '{other}'"
            ))),
        }
    }
}

mod serde_kanban_state {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use teamloom_formal::kanban_cas::KanbanCardState;

    pub fn serialize<S: Serializer>(val: &KanbanCardState, ser: S) -> Result<S::Ok, S::Error> {
        let s = match val {
            KanbanCardState::Backlog => "backlog",
            KanbanCardState::Todo => "todo",
            KanbanCardState::Active => "active",
            KanbanCardState::Review => "review",
            KanbanCardState::Blocked => "blocked",
            KanbanCardState::Done => "done",
            KanbanCardState::Canceled => "canceled",
        };
        ser.serialize_str(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<KanbanCardState, D::Error> {
        let raw = String::deserialize(de)?;
        match raw.as_str() {
            "backlog" => Ok(KanbanCardState::Backlog),
            "todo" => Ok(KanbanCardState::Todo),
            "active" => Ok(KanbanCardState::Active),
            "review" => Ok(KanbanCardState::Review),
            "blocked" => Ok(KanbanCardState::Blocked),
            "done" => Ok(KanbanCardState::Done),
            "canceled" => Ok(KanbanCardState::Canceled),
            other => Err(de::Error::custom(format!(
                "unknown KanbanCardState '{other}'"
            ))),
        }
    }
}
