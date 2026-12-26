//! Durable review evidence. Full identities stay in SQLite, including before later corrections.

use rusqlite::{params, Connection, OptionalExtension};
use teamloom_formal::circuit::{CircuitState, GateVerdict};
use teamloom_formal::review::{classify_review, effective_gate, PatchGate, ReviewDisposition};

use super::{format_gate_verdict, parse_gate_verdict};
use crate::TeamLoomError;

/// Store a fresh report in the caller's transaction. Any later validation failure rolls it back.
#[allow(clippy::too_many_arguments)]
pub(super) fn record(
    tx: &Connection,
    pr: u32,
    patch: &str,
    delivery: bool,
    reviewer: &str,
    verdict: GateVerdict,
    digest: Option<&str>,
    current: CircuitState,
    reviewer_num: u32,
) -> Result<bool, TeamLoomError> {
    let known: Option<bool> = tx.query_row(
        "SELECT pr_number=?2 AND patch_hash=?3 AND is_delivery=?4 AND reviewer_team=?5 AND verdict=?6
         FROM pr_review_reports WHERE report_sha256 = ?1",
        params![digest, pr, patch, delivery, reviewer, format_gate_verdict(verdict)],
        |row| row.get(0),
    ).optional()?;
    let (owner, prior) = if delivery {
        (current.delivery_team, current.delivery_verdict)
    } else {
        (current.verifier_team, current.verifier_verdict)
    };
    match classify_review(
        known,
        digest.is_some(),
        prior,
        owner == Some(reviewer_num),
        current.round_has_objection,
        verdict,
    ) {
        ReviewDisposition::Replay => Ok(false),
        ReviewDisposition::Conflict => Err(TeamLoomError::Conflict(
            "review report already bound to a different judgment".into(),
        )),
        ReviewDisposition::MissingReport => Err(TeamLoomError::Conflict(
            "lifting a HOLD requires a new PASS report".into(),
        )),
        ReviewDisposition::Apply => {
            tx.execute(
                "INSERT INTO pr_review_reports(report_sha256, pr_number, patch_hash, is_delivery, reviewer_team, verdict)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![digest, pr, patch, delivery, reviewer, format_gate_verdict(verdict)],
            )?;
            Ok(true)
        }
    }
}

pub(super) fn latest(
    tx: &Connection,
    pr: u32,
    patch: &str,
    delivery: bool,
) -> Result<(PatchGate, Option<String>), TeamLoomError> {
    let row = tx
        .query_row(
            "SELECT t.team_num, r.reviewer_team, r.verdict, r.report_sha256 IS NOT NULL
         FROM pr_review_reports r LEFT JOIN teams t ON t.team_name = r.reviewer_team
         WHERE r.pr_number=?1 AND r.patch_hash=?2 AND r.is_delivery=?3
         ORDER BY r.seq DESC LIMIT 1",
            params![pr, patch, delivery],
            |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((team, name, verdict, identified)) = row else {
        return Ok((effective_gate(0, GateVerdict::Pending, false), None));
    };
    let gate = effective_gate(team, parse_gate_verdict(&verdict)?, identified);
    Ok((gate, gate.team.map(|_| name)))
}
