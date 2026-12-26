//! Durable single-flight permits for one target branch per control plane.
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use teamloom_formal::circuit::{check_request_merge_permit, MergeConformity};
use teamloom_formal::permit::{conforms, decide, may_abandon, release_after_failure, Decision};
use uuid::Uuid;

use super::{PrCircuitRecord, TeamLoomStore};
use crate::{guard::validate_git_oid, TeamLoomError};

/// The id binds a negative repository readback to one specific attempt.
#[derive(Debug, Serialize)]
pub struct MergePermit {
    /// Newly allocated id. Reconcile an ambiguous result before any retry.
    pub permit_id: String,
    /// Exact code and approvals covered by this permit.
    #[serde(flatten)]
    pub circuit: PrCircuitRecord,
}

/// Non-merge outcomes supplied by the repository adapter.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MergeResult {
    /// Repository queue still owns the operation.
    Queued,
    /// Repository confirms this attempt did not merge.
    NotMerged,
}

fn base_current(conn: &Connection, base: &str) -> Result<bool, TeamLoomError> {
    let tip = conn.query_row("SELECT json_extract(detail_json, '$.merge_commit_sha')
        FROM audit_events WHERE category='circuit' AND json_extract(detail_json,'$.action')='observe_pr_merge'
        ORDER BY event_seq DESC LIMIT 1", [], |r| r.get::<_,String>(0)).optional()?;
    Ok(tip.is_none_or(|sha| sha == base))
}

impl TeamLoomStore {
    fn eligible(
        conn: &Connection,
        pr: u32,
        team: Option<&str>,
        operator: bool,
        now: u64,
        head: Option<&str>,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        let loaded = Self::load_circuit_full_tx(conn, pr)?;
        let header = Self::active_role_holder_tx(conn, "pm-header", now)?
            .ok_or_else(|| TeamLoomError::Forbidden("no active header".into()))?;
        let (actor, role) = Self::resolve_actor_tx(conn, team, operator)?;
        check_request_merge_permit(loaded.formal, actor, role, header)
            .map_err(TeamLoomError::CircuitViolation)?;
        Self::check_pr_evidence_tx(conn, pr)?;
        Self::check_review_roles_tx(conn, &loaded.record)?;
        let existing: Option<(u32, String, String)> = conn
            .query_row("SELECT pr, head, attempt FROM merge_permit", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        match decide(
            existing.is_some(),
            head.is_none_or(|h| h == loaded.record.head_sha),
            base_current(conn, &loaded.record.base_sha)?,
        ) {
            Decision::InDoubt => {
                let (pending, sha, id) =
                    existing.ok_or_else(|| TeamLoomError::Storage("permit missing".into()))?;
                Err(TeamLoomError::Conflict(format!(
                    "in_doubt: reconcile PR {pending} head {sha} permit {id}"
                )))
            }
            Decision::Stale => Err(TeamLoomError::Conflict(
                "stale head or target, sync before merging".into(),
            )),
            Decision::Execute => Ok(loaded.record),
        }
    }

    /// Evaluate the gates without reserving a merge or appending an audit entry.
    pub fn check_merge_readiness(
        &self,
        pr: u32,
        team: Option<&str>,
        operator: bool,
        now: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction()?;
        Self::eligible(&tx, pr, team, operator, now, None)
    }

    /// Authorize the current circuit, returning the exact head under the permit.
    pub fn request_merge_permit(
        &self,
        pr: u32,
        team: Option<&str>,
        operator: bool,
        now: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.issue_merge_permit(pr, None, team, operator, now)
            .map(|p| p.circuit)
    }

    /// Reserve the single merge slot and commit before responding.
    pub fn issue_merge_permit(
        &self,
        pr: u32,
        head: Option<&str>,
        team: Option<&str>,
        operator: bool,
        now: u64,
    ) -> Result<MergePermit, TeamLoomError> {
        if let Some(h) = head {
            validate_git_oid("head_sha", h)?;
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let c = Self::eligible(&tx, pr, team, operator, now, head)?;
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO merge_permit (slot,pr,head,base,patch,attempt) VALUES (1,?1,?2,?3,?4,?5)",
            params![pr, c.head_sha, c.base_sha, c.patch_hash, id],
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            team.unwrap_or("operator"),
            &pr.to_string(),
            serde_json::json!({"action":"request_merge_permit","head_sha":c.head_sha,
            "patch_hash":c.patch_hash,"permit_id":id}),
            now,
        )?;
        tx.commit()?;
        Ok(MergePermit {
            permit_id: id,
            circuit: c,
        })
    }

    /// A terminal negative report can release only its own attempt, even on a repeated head.
    pub fn record_merge_result(
        &self,
        pr: u32,
        head: &str,
        id: &str,
        result: MergeResult,
        now: u64,
    ) -> Result<(), TeamLoomError> {
        validate_git_oid("head_sha", head)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let exact = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM merge_permit WHERE pr=?1 AND head=?2 AND attempt=?3)",
            params![pr, head, id],
            |r| r.get::<_, bool>(0),
        )?;
        if !exact {
            return Err(TeamLoomError::Conflict("unknown or stale permit".into()));
        }
        if release_after_failure(exact, result == MergeResult::NotMerged) {
            tx.execute("DELETE FROM merge_permit WHERE attempt=?1", params![id])?;
        }
        Self::append_audit_tx(
            &tx,
            "circuit",
            "repo-sync",
            &pr.to_string(),
            serde_json::json!({"action":"record_merge_result","result":result,"permit_id":id}),
            now,
        )?;
        tx.commit()?;
        Ok(())
    }
}

pub(super) fn check_abandon(conn: &Connection, pr: u32) -> Result<(), TeamLoomError> {
    let pending = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM merge_permit WHERE pr=?1)",
        [pr],
        |r| r.get(0),
    )?;
    if !may_abandon(pending) {
        return Err(TeamLoomError::Conflict(
            "reconcile pending merge before abandoning".into(),
        ));
    }
    Ok(())
}

pub(super) fn settle(
    conn: &Connection,
    pr: &PrCircuitRecord,
    head: &str,
    green: bool,
) -> Result<MergeConformity, TeamLoomError> {
    let exact = conn.query_row("SELECT EXISTS(SELECT 1 FROM merge_permit WHERE pr=?1 AND head=?2 AND base=?3 AND patch=?4)",
        params![pr.pr_number,head,pr.base_sha,pr.patch_hash],|r|r.get(0))?;
    conn.execute("DELETE FROM merge_permit WHERE pr=?1", [pr.pr_number])?;
    Ok(
        if conforms(exact, green, base_current(conn, &pr.base_sha)?) {
            MergeConformity::Conforming
        } else {
            MergeConformity::OutOfBand
        },
    )
}
