//! A retrospective is a read model. Missing observations never imply approval.
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use teamloom_symphony::KanbanSprint;

use crate::{store::PrCircuitRecord, TeamLoomError};

/// Counts are exposed alongside durations so the caller can distinguish no samples from zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wave {
    /// Number of distinct observed merges.
    pub merged: usize,
    /// Merges with both independent PASS records on the final patch.
    pub four_eye_pass: usize,
    /// Merges recorded as conforming by the gate.
    pub conforming: usize,
    /// Sync operations that retained the patch identity.
    pub preserved: u64,
    /// Sync operations with a recorded patch comparison.
    pub syncs: u64,
    /// Count of merges with valid start and end times.
    pub timed: u64,
    /// Sum of registration to first merge observation durations.
    pub total_cycle_ms: u64,
    /// Recorded objection rounds across all circuits.
    pub objections: u64,
    /// Merges with a last review at or before observation.
    pub reviewed: u64,
    /// Sum of elapsed time from the last recorded review to observing the merge.
    pub total_after_review_ms: u64,
}

/// All circuits and per-sprint views. A PR linked from several cards counts once per view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retro {
    /// Unfiltered circuit history, including PRs without a corresponding card.
    pub overall: Wave,
    /// Aggregates for linked cards by sprint scope.
    pub sprints: BTreeMap<String, Wave>,
    /// De-duplicated totals across all sprints of each project.
    #[serde(default)]
    pub projects: BTreeMap<String, Wave>,
}

impl Retro {
    pub(crate) fn load(
        db: &Connection,
        circuits: &[PrCircuitRecord],
        sprints: &[KanbanSprint],
        projects: &[crate::store::KanbanProject],
    ) -> Result<Self, TeamLoomError> {
        let mut query = db.prepare(
            "WITH history AS (
                SELECT subject, created_ms, json_extract(detail_json,'$.action') AS action,
                       json_extract(detail_json,'$.patch_preserved') AS kept
                FROM audit_events WHERE category='circuit'
             )
             SELECT subject, min(created_ms) FILTER (WHERE action='register_pr_circuit'),
                    min(created_ms) FILTER (WHERE action='observe_pr_merge'),
                    count(kept) FILTER (WHERE action='sync_pr_head'),
                    count(*) FILTER (WHERE action='sync_pr_head' AND kept=1),
                    max(created_ms) FILTER (WHERE action='record_pr_review')
             FROM history GROUP BY subject",
        )?;
        let times = query
            .query_map([], |row| {
                let start = row
                    .get::<_, Option<i64>>(1)?
                    .and_then(|ms| u64::try_from(ms).ok());
                let end = row
                    .get::<_, Option<i64>>(2)?
                    .and_then(|ms| u64::try_from(ms).ok());
                Ok((
                    row.get::<_, String>(0)?,
                    (
                        start.zip(end).and_then(|(a, b)| b.checked_sub(a)),
                        row.get::<_, Option<i64>>(5)?
                            .and_then(|ms| u64::try_from(ms).ok())
                            .zip(end)
                            .and_then(|(a, b)| b.checked_sub(a)),
                        u64::try_from(row.get::<_, i64>(3)?).unwrap_or_default(),
                        u64::try_from(row.get::<_, i64>(4)?).unwrap_or_default(),
                    ),
                ))
            })?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let mut result = Self::default();
        let mut links = BTreeMap::<u32, BTreeSet<&str>>::new();
        for sprint in sprints {
            for number in sprint.cards.values().filter_map(|card| card.pr_number) {
                links.entry(number).or_default().insert(&sprint.scope);
            }
        }
        for pr in circuits {
            let (duration, after_review, syncs, preserved) = times
                .get(&pr.pr_number.to_string())
                .copied()
                .unwrap_or_default();
            let add = |wave: &mut Wave| {
                wave.objections += u64::from(pr.objection_count);
                wave.syncs += syncs;
                wave.preserved += preserved;
                if pr.status == "merged" {
                    wave.merged += 1;
                    wave.conforming +=
                        usize::from(pr.merge_conformity.as_deref() == Some("conforming"));
                    wave.four_eye_pass += usize::from(
                        pr.verifier_verdict == "pass"
                            && pr.delivery_verdict == "pass"
                            && pr.verifier_team.is_some()
                            && pr.delivery_team.is_some()
                            && pr.verifier_team != pr.delivery_team,
                    );
                    if let Some(ms) = after_review {
                        wave.reviewed += 1;
                        wave.total_after_review_ms = wave.total_after_review_ms.saturating_add(ms);
                    }
                    if let Some(ms) = duration {
                        wave.timed += 1;
                        wave.total_cycle_ms = wave.total_cycle_ms.saturating_add(ms);
                    }
                }
            };
            add(&mut result.overall);
            if let Some(scopes) = links.get(&pr.pr_number) {
                for project in projects {
                    if scopes.iter().any(|scope| project.scopes.contains(*scope)) {
                        add(result.projects.entry(project.project.clone()).or_default());
                    }
                }
                for &scope in scopes {
                    add(result.sprints.entry(scope.to_owned()).or_default());
                }
            }
        }
        Ok(result)
    }
}
