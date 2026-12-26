//! Explicit, operator-owned routes. A seat or envelope alone never grants terminal access.

use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use teamloom_formal::a2a_guard::is_visible_in_unread_inbox;
use teamloom_formal::circuit::ActorRole;
use teamloom_formal::wake::{route_ready, step_relay, WakeAction};

use super::{
    now_epoch_ms, parse_actor_role, parse_message_status, parse_seat_state, TeamLoomStore,
};
use crate::guard::validate_identifier;
use crate::runtime::{
    build_wake_notice, is_rule, HostTransport, MultiplexerKind, RuntimeController,
};
use crate::TeamLoomError;

/// Trusted binding from server configuration, independent of API-supplied seat metadata.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WakeRoute {
    team: String,
    host: String,
    session_id: String,
    pane_id: String,
    transport: HostTransport,
    #[serde(default)]
    restart_limit: u32,
}

impl WakeRoute {
    /// Parse the server's allowlist, rejecting ambiguous team or terminal assignments.
    pub fn parse_routes(bytes: &[u8]) -> Result<Vec<Self>, TeamLoomError> {
        let routes: Vec<Self> = serde_json::from_slice(bytes)
            .map_err(|_| TeamLoomError::InvalidInput("invalid wake config".into()))?;
        for (i, route) in routes.iter().enumerate() {
            for (field, value) in [
                ("team", &route.team),
                ("host", &route.host),
                ("session_id", &route.session_id),
                ("pane_id", &route.pane_id),
            ] {
                validate_identifier(field, value)?;
            }
            if let HostTransport::Ssh { target } = &route.transport {
                validate_identifier("ssh_target", target)?;
            }
            if !route.pane_id.bytes().all(|b| b.is_ascii_digit())
                || routes[..i].iter().any(|other| {
                    other.team == route.team
                        || (other.pane_id == route.pane_id
                            && (other.host == route.host || other.transport == route.transport))
                })
            {
                return Err(TeamLoomError::InvalidInput(
                    "expected a unique team and numeric Tern pane".into(),
                ));
            }
        }
        Ok(routes)
    }

    /// Acquire one pending envelope or try a bounded recovery, with no DB lock held over I/O.
    pub fn poll(&self, store: &TeamLoomStore) -> Result<bool, TeamLoomError> {
        let pending = {
            let conn = store.lock_conn()?;
            let Some(role) = self.active_role(&conn, now_epoch_ms())? else {
                return Ok(false);
            };
            conn.query_row(
                "SELECT msg_id, from_team FROM a2a_messages AS a
                 WHERE wake_pending = 1 AND durably_settled = 0 AND expires_ms > ?1
                 AND (lease_until_ms IS NULL OR lease_until_ms <= ?1)
                 AND ((target_kind = 'team' AND target_value = ?2)
                      OR (target_kind = 'role' AND target_value = ?3))
                 AND NOT EXISTS (SELECT 1 FROM wake_claims WHERE msg_id = a.msg_id
                                 AND team_name = ?2 AND session_id = ?4)
                 ORDER BY seq LIMIT 1",
                params![
                    i64::try_from(now_epoch_ms()).unwrap_or(i64::MAX),
                    self.team,
                    role,
                    self.session_id
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        };
        let msg_id = pending.as_ref().map(|(id, _)| id.as_str());
        let text = match &pending {
            Some((id, sender)) => build_wake_notice(&self.team, sender, id)?,
            None if self.restart_limit > 0 => {
                "Resume the interrupted turn from the last confirmed step.".into()
            }
            None => return Ok(false),
        };
        let mut claimed = false;
        let result = RuntimeController.submit(
            &self.transport,
            MultiplexerKind::Tern,
            &self.pane_id,
            &text,
            |history| {
                let dropped = stream_interrupted(history);
                if claimed {
                    let conn = store.lock_conn()?;
                    return Ok((msg_id.is_some() || dropped) && self.current(&conn, msg_id)?);
                }
                claimed = self.reserve(store, msg_id, dropped)?;
                Ok(claimed)
            },
        );
        if claimed {
            let delivered = matches!(result, Ok(true));
            if let Some(id) = msg_id {
                store.record_wake_attempt(id, delivered)?;
            }
            let mut conn = store.lock_conn()?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            TeamLoomStore::append_audit_tx(
                &tx,
                "wake",
                &self.team,
                msg_id.unwrap_or("stream"),
                serde_json::json!({"action":"terminal_attempt_finished","delivered":delivered}),
                now_epoch_ms(),
            )?;
            tx.commit()?;
        }
        result
    }

    fn active_role(&self, conn: &Connection, now: u64) -> Result<Option<String>, TeamLoomError> {
        let seat = match TeamLoomStore::load_seat_tx(conn, &self.team, now) {
            Ok(seat) => seat,
            Err(TeamLoomError::NotFound(_)) => return Ok(None),
            Err(other) => return Err(other),
        };
        let role = parse_actor_role(&seat.role)?;
        let bound = role != ActorRole::HistoricalPm
            && seat.host == self.host
            && seat.session_id.as_ref() == Some(&self.session_id)
            && seat.pane_id.as_ref() == Some(&self.pane_id);
        let unique: bool = conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM teams WHERE host = ?1 AND pane_id = ?2 AND team_name != ?3)",
            params![self.host, self.pane_id, self.team], |r| r.get(0)
        )?;
        if !route_ready(bound, unique, parse_seat_state(&seat.state)?) {
            return Ok(None);
        }
        if matches!(role, ActorRole::PmHeader | ActorRole::PmPair)
            && !TeamLoomStore::is_active_role_holder_tx(conn, seat.team_num, role, now)?
        {
            return Ok(None);
        }
        Ok(Some(seat.role))
    }

    fn current(&self, conn: &Connection, msg_id: Option<&str>) -> Result<bool, TeamLoomError> {
        let now = now_epoch_ms();
        let Some(role) = self.active_role(conn, now)? else {
            return Ok(false);
        };
        let Some(id) = msg_id else { return Ok(true) };
        let rec = TeamLoomStore::load_a2a_by_id_tx(conn, id)?;
        let targeted = match rec.target_kind.as_str() {
            "team" => self.team == rec.target_value,
            "role" => role == rec.target_value,
            _ => false,
        };
        Ok(targeted
            && rec.wake_pending
            && is_visible_in_unread_inbox(
                parse_message_status(&rec.status),
                rec.durably_settled,
                rec.expires_ms,
                rec.lease_until_ms,
                now,
            ))
    }

    // Persist intent before any terminal side effect. After ambiguous I/O or a crash the inbox
    // remains authoritative, and no second worker can resubmit this notice.
    fn reserve(
        &self,
        store: &TeamLoomStore,
        msg_id: Option<&str>,
        dropped: bool,
    ) -> Result<bool, TeamLoomError> {
        let mut conn = store.lock_conn()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let ready = self.current(&tx, msg_id)?;
        let (attempts, latched) = tx
            .query_row(
                "SELECT attempts, latched FROM stream_retries
                 WHERE team_name = ?1 AND session_id = ?2",
                params![self.team, self.session_id],
                |r| Ok((r.get::<_, u32>(0)?, r.get::<_, bool>(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let (action, used, seen) = step_relay(
            ready,
            msg_id.is_some(),
            dropped,
            latched,
            attempts,
            self.restart_limit,
        );
        if (used, seen) != (attempts, latched) {
            tx.execute(
                "INSERT OR REPLACE INTO stream_retries(team_name, session_id, attempts, latched)
                 VALUES (?1, ?2, ?3, ?4)",
                params![self.team, self.session_id, used, seen],
            )?;
        }
        if action == WakeAction::Notify
            && tx.execute(
                "INSERT OR IGNORE INTO wake_claims(msg_id, team_name, session_id)
                 VALUES (?1, ?2, ?3)",
                params![msg_id, self.team, self.session_id],
            )? == 0
        {
            return Ok(false);
        }
        if action != WakeAction::Defer {
            TeamLoomStore::append_audit_tx(
                &tx,
                "wake",
                &self.team,
                msg_id.unwrap_or("stream"),
                serde_json::json!({"action":"terminal_attempt_reserved","restart_count":used}),
                now_epoch_ms(),
            )?;
        }
        tx.commit()?;
        Ok(action != WakeAction::Defer)
    }
}

fn stream_interrupted(history: &str) -> bool {
    history
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_rule(line))
        .is_some_and(|line| {
            let line = line.trim_start_matches('⎿').trim_start();
            matches!(
                line,
                "API Error: The response stopped arriving."
                    | "API Error: The response stopped arriving. Please try again."
            )
        })
}
