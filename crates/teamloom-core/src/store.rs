//! ACID SQLite WAL persistence engine calling `teamloom-formal` on every state transition.

pub mod permit;
mod review;
pub mod wake;
use std::collections::{BTreeMap, BTreeSet};
pub mod schedule;

use schedule::{Schedule, ScheduleView};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use teamloom_formal::a2a_guard::{
    evaluate_reply_settlement, is_visible_in_unread_inbox, resolve_idempotency, A2aMessageKind,
    EnvelopeTarget, IdempotencyOutcome, MessageStatus,
};
use teamloom_formal::circuit::{
    init_circuit, step_abandon_circuit, step_judge_accept_residuals, step_judge_grant_round,
    step_observe_merge, step_record_ci, step_record_review, step_sync_head, ActorRole, CiState,
    CircuitState, CircuitStatus, GateVerdict, InitialCircuitInput, MergeConformity,
};
use teamloom_formal::durable::{
    step_deliver_signal, step_park_task, step_record_restart, DurableStatus, SignalDeliveryInput,
    SignalDeliveryOutcome, SignalSlotState, WaitPolicy, WakeKind,
};
use teamloom_formal::journal::{
    lookup_replay_journal, validate_law_ratification, validate_teamwork_run_transition,
    JournalLookup, TeamworkRunState,
};
use teamloom_formal::kanban_cas::check_project_write;
use teamloom_formal::repository;
use teamloom_formal::seat_handoff::{
    check_mutation_epoch, effective_seat_state, select_reviewer_route, step_role_handoff,
    validate_seat_upsert, verify_seat_credential, ReviewerRoute, SeatSnapshot, SeatState,
};
use teamloom_formal::symphony::{
    amend_plan, check_lease_timeout, check_submission, independent_reviewer, next_symphony_phase,
    register_plan, step_accept_issue, step_invalidate_acceptance, step_recover_uncertain,
    CapacityCeilings, ProjectMode, SymphonyError, SymphonyPhase, SymphonyStage,
};
use teamloom_symphony::{
    apply_kanban_mutation, KanbanCard, KanbanMutationResult, KanbanSprint, SymphonyPoolSpec,
    SymphonyWorkItem,
};
use uuid::Uuid;

use crate::error::TeamLoomError;
use crate::guard::{
    detect_secret_pattern, nonzero_digest_u64, sha256_hex, validate_english_a2a_text,
    validate_git_oid, validate_identifier, validate_shared_rel_path, verify_sha256_match,
};

/// Current UTC epoch timestamp in milliseconds.
pub fn now_epoch_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

/// Authenticated caller context resolved from an operator or per-seat Bearer token (`T5..T7`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedCaller {
    /// True iff authenticated with the human operator master token.
    pub is_operator: bool,
    /// Bound numeric seat ID when authenticated with a per-seat token.
    pub bound_team_num: Option<u32>,
    /// Bound seat name when authenticated with a per-seat token.
    pub bound_team_name: Option<String>,
    /// Bound seat role when authenticated with a per-seat token.
    pub bound_role: Option<ActorRole>,
}

/// Public seat record returned by roster queries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatRecord {
    /// Internal numeric ID.
    pub team_num: u32,
    /// Unique team identifier.
    pub team_name: String,
    /// Assigned role.
    pub role: String,
    /// Host name.
    pub host: String,
    /// Heterogeneous CLI client (`claude`, `agy`, `codex`, ...).
    pub client: String,
    /// Optional native CLI session UUID.
    pub session_id: Option<String>,
    /// Optional Tern/tmux pane identifier.
    pub pane_id: Option<String>,
    /// Optional confined worktree directory.
    pub worktree: Option<String>,
    /// Effective runtime state after `effective_seat_state` cooldown normalization (`C18`).
    pub state: String,
    /// Optional UTC ms timestamp when quota cooldown expires.
    pub quota_until_ms: Option<u64>,
    /// Monotonic fencing epoch (`T7`, `C16b`).
    pub epoch: u64,
    /// Last heartbeat/update UTC ms.
    pub updated_ms: u64,
}

/// Attachment metadata embedded in an A2A envelope (`C15`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    /// Logical attachment name.
    pub name: String,
    /// Content MIME or schema identifier (`teamloom.<record>/v1` or `application/json`).
    pub schema: String,
    /// Confined relative path under `shared_workspace_dir`.
    pub rel_path: String,
    /// Expected 64-hex SHA-256 digest verified before send and on read (`C15`).
    pub sha256: String,
    /// Byte length.
    pub bytes: u64,
}

/// Request payload to send a Duplex A2A envelope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendA2aRequest {
    /// Sender team name.
    pub from_team: String,
    /// Target recipient team name (mutually exclusive with `to_role_seat`).
    pub to_team: Option<String>,
    /// Target role seat (`"pm-header"` or `"pm-pair"` — `N5` seat-addressed mail!).
    pub to_role_seat: Option<String>,
    /// Message kind (`dispatch`, `question`, `critique`, `decision`, `result`, `progress`, `ack`, `handoff`).
    pub kind: String,
    /// Optional parent `msg_id` when replying.
    pub in_reply_to: Option<String>,
    /// Optional sender-scoped idempotency key (`C9a`, `C9b`).
    pub idempotency_key: Option<String>,
    /// Single-line English subject.
    pub subject: String,
    /// Multi-line English Markdown body.
    pub body_en: String,
    /// Structured machine-readable shared workspace attachments.
    pub attachments: Vec<AttachmentRef>,
    /// Envelope TTL in milliseconds (default `86_400_000`).
    pub ttl_ms: u64,
    /// Whether a terminal wake notice is requested (`C13`).
    pub request_wake: bool,
}

/// Stored Duplex A2A message record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct A2aMessageRecord {
    /// Monotonic global sequence number.
    pub seq: u64,
    /// Unique message UUID.
    pub msg_id: String,
    /// Conversation thread root `msg_id`.
    pub thread_id: String,
    /// Parent `msg_id` if a reply.
    pub in_reply_to: Option<String>,
    /// Sender team name.
    pub from_team: String,
    /// `"team"` or `"role"`.
    pub target_kind: String,
    /// Recipient team name or role name.
    pub target_value: String,
    /// Envelope kind.
    pub kind: String,
    /// Optional sender-scoped idempotency key.
    pub idempotency_key: Option<String>,
    /// Validated English subject.
    pub subject: String,
    /// Validated English Markdown body.
    pub body_en: String,
    /// Verified attachments.
    pub attachments: Vec<AttachmentRef>,
    /// Immutable SHA-256 over canonical envelope contents.
    pub envelope_sha256: String,
    /// `"queued"`, `"delivered"`, or `"acked"`.
    pub status: String,
    /// True once explicitly settled by the authorized recipient or substantive reply.
    pub durably_settled: bool,
    /// Optional visibility lease expiry timestamp (`C12`).
    pub lease_until_ms: Option<u64>,
    /// Envelope expiry timestamp (`C10`).
    pub expires_ms: u64,
    /// True when terminal wake delivery is still pending (`C13`).
    pub wake_pending: bool,
    /// Child `msg_id` that substantively answered this request, if any (`I12`).
    pub replied_msg_id: Option<String>,
    /// Creation timestamp in UTC ms.
    pub created_ms: u64,
}

/// Public snapshot of a tracked PR Gate-Loop Circuit (`LAW-01`, `LAW-02`, `LAW-04`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCircuitRecord {
    /// GitHub pull request number.
    pub pr_number: u32,
    /// Builder owner team name.
    pub owner_team: String,
    /// Current 40-hex head commit SHA.
    pub head_sha: String,
    /// Target base branch 40-hex commit SHA.
    pub base_sha: String,
    /// Service-computed 40-hex `git patch-id --verbatim` hash (`C4`, `I3`).
    pub patch_hash: String,
    /// Review-round objection count (`C2a`).
    pub objection_count: u32,
    /// True iff current patch round already recorded an objection.
    pub round_has_objection: bool,
    /// Configured objection limit (`default = 2`).
    pub max_objections: u32,
    /// Judge grants consumed so far.
    pub judge_grants_used: u32,
    /// Maximum Judge grants permitted (`T6`).
    pub max_judge_grants: u32,
    /// Lifecycle status (`open`, `remediating`, `tripped_gate_loop`, `merged`, `abandoned`).
    pub status: String,
    /// CI rollup state (`pending`, `success`, `failure`).
    pub ci_state: String,
    /// Assigned independent PR verifier team, if any.
    pub verifier_team: Option<String>,
    /// Independent verifier verdict (`pending`, `pass`, `hold`).
    pub verifier_verdict: String,
    /// Assigned independent delivery reviewer team, if any.
    pub delivery_team: Option<String>,
    /// Independent delivery verdict (`pending`, `pass`, `hold`).
    pub delivery_verdict: String,
    /// Single-round Judge override objection level, if granted (`C5`).
    pub override_objection_granted: Option<u32>,
    /// Exact `patch_hash` whose verifier `Hold` was waived via `accept_residuals` (`T12`).
    pub residual_accepted_patch_hash: Option<String>,
    /// Landed merge commit SHA once `observe_merge` runs.
    pub merge_commit_sha: Option<String>,
    /// `"conforming"` or `"out_of_band"` (`C6a`, `T11`).
    pub merge_conformity: Option<String>,
    /// Last updated UTC ms.
    pub updated_ms: u64,
}

/// Ratified constitutional law record (`C7`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LawRecord {
    /// Law identifier (e.g. `"LAW-01"`).
    pub law_id: String,
    /// Strictly monotonic law version (`>= 1`).
    pub version: u32,
    /// Short English title.
    pub title: String,
    /// Full English specification text.
    pub body_en: String,
    /// Active `pm-header` team that co-ratified this version.
    pub header_ratifier: String,
    /// Distinct active `pm-pair` team that co-ratified this version.
    pub pair_ratifier: String,
    /// Ratification UTC ms.
    pub ratified_ms: u64,
}

/// Append-only audit event record (`N9`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    /// Monotonic event cursor sequence.
    pub event_seq: u64,
    /// Event category, e.g. `a2a`, `artifact`, `durable`, `circuit` or `law`.
    pub category: String,
    /// Acting seat, `operator` or `sdk` for unattributed local calls.
    pub actor: String,
    /// Target identifier.
    pub subject: String,
    /// Structured JSON event payload.
    pub detail: serde_json::Value,
    /// Event UTC ms.
    pub created_ms: u64,
}

/// Durable task snapshot (`@earendil-works/pi-durable` synthesis).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableTaskRecord {
    /// Task identifier.
    pub task_id: String,
    /// Owning team name.
    pub owner_team: String,
    /// Lifecycle status (`runnable`, `running`, `sleeping`, `terminal`, `faulted`, `aborted`).
    pub status: String,
    /// Consecutive restart count since last clean park.
    pub restarts: u32,
    /// Fault breaker limit.
    pub restart_limit: u32,
    /// Active wait policy (`"any"` or `"all"`), when parked.
    pub wait_policy: Option<String>,
    /// Signal keys `(signal_name, signal_key)` currently awaited.
    pub wait_signals: Vec<(String, String)>,
    /// Optional sleep deadline in UTC ms.
    pub wait_until_ms: Option<u64>,
    /// Last wake cause (`still_sleeping`, `early_signal`, `live_signal`, `deadline_expired`).
    pub last_wake_kind: String,
    /// Delivered signal payloads captured for this task (`T10`).
    #[serde(default)]
    pub signalled_payloads: Vec<serde_json::Value>,
    /// Updated UTC ms.
    pub updated_ms: u64,
}

/// Persistent grouping of globally unique sprint scopes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KanbanProject {
    /// Stable identifier used in the board URL.
    pub project: String,
    /// Archived projects reject content and membership changes.
    pub frozen: bool,
    /// Sprint scopes bound to this project.
    pub scopes: BTreeSet<String>,
}

/// High-level system telemetry summary returned by `/api/status` and `/board`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemStatusSnapshot {
    /// Current leader fencing epoch (`T7`).
    pub leader_epoch: u64,
    /// Symphony project mode (`"active_build"` or `"frozen"`).
    pub project_mode: String,
    /// Total accepted Symphony points.
    pub project_points: u32,
    /// Registered multi-host daemon seats.
    pub teams: Vec<SeatRecord>,
    /// Tracked PR gate-loop circuits.
    pub pr_circuits: Vec<PrCircuitRecord>,
    /// Kanban sprint summaries.
    pub kanban_sprints: Vec<KanbanSprint>,
    /// Optional project groups. Existing unassigned sprints stay visible in the all-sprint view.
    #[serde(default)]
    pub kanban_projects: Vec<KanbanProject>,
    /// Symphony work items with derived effective phases.
    pub symphony_issues: Vec<(SymphonyWorkItem, String)>,
    /// Matching capacity and dependency observations, without claiming work.
    #[serde(default)]
    pub schedule: ScheduleView,
    /// Bilaterally ratified constitutional laws (`C7`).
    #[serde(default)]
    pub laws: Vec<LawRecord>,
    /// Descriptive retrospective, independent of merge authorization.
    #[serde(default)]
    pub retro: crate::retro::Retro,
    /// Total A2A messages stored.
    pub total_a2a_messages: u64,
    /// Unsettled unread A2A messages.
    pub unread_a2a_messages: u64,
}

/// Thread-safe SQLite WAL store and confined shared-artifact directory manager.
#[derive(Clone)]
pub struct TeamLoomStore {
    conn: Arc<Mutex<Connection>>,
    git_dir: Option<PathBuf>,
    repository_token_digest: Option<String>,
    repository_actor: &'static str,
    expected_epoch: Option<u64>,
    require_operator_epoch: bool,
    require_review_session: bool,
    audit_actor: Option<String>,
    shared_dir: PathBuf,
}

// A corrupt record must not hide pins or turn a CAS update into an empty replacement.
fn decode_sprint(raw: &str) -> Result<KanbanSprint, TeamLoomError> {
    serde_json::from_str(raw).map_err(|e| TeamLoomError::Storage(format!("invalid sprint: {e}")))
}

impl TeamLoomStore {
    /// Open or initialize a `TeamLoomStore` at `db_path` with `shared_dir` for cross-host artifacts.
    pub fn open(
        db_path: &Path,
        shared_dir: &Path,
        operator_token: Option<&str>,
    ) -> Result<Self, TeamLoomError> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::create_dir_all(shared_dir)?;
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA fullfsync = ON;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            expected_epoch: None,
            require_operator_epoch: false,
            require_review_session: false,
            git_dir: None,
            repository_token_digest: None,
            repository_actor: "repository-sdk",
            audit_actor: None,
            shared_dir: shared_dir.to_path_buf(),
        };
        store.init_schema(operator_token)?;
        Ok(store)
    }

    /// Open an isolated in-memory + temp-dir store for deterministic unit/property tests.
    pub fn open_in_memory(shared_dir: &Path, operator_token: &str) -> Result<Self, TeamLoomError> {
        fs::create_dir_all(shared_dir)?;
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            expected_epoch: None,
            require_operator_epoch: false,
            require_review_session: false,
            git_dir: None,
            repository_token_digest: None,
            repository_actor: "repository-sdk",
            audit_actor: None,
            shared_dir: shared_dir.to_path_buf(),
        };
        store.init_schema(Some(operator_token))?;
        Ok(store)
    }

    /// Set a local, trusted bare repository as the source for every PR registration and sync.
    pub fn with_git_dir(mut self, path: &Path) -> Result<Self, TeamLoomError> {
        self.git_dir = Some(crate::repository::bare_dir(path)?);
        Ok(self)
    }

    /// Configure a reporting-only credential. Existing seat and operator tokens cannot be reused.
    pub fn with_repository_token(mut self, token: &str) -> Result<Self, TeamLoomError> {
        let token = token.trim();
        if token.is_empty()
            || !matches!(
                self.authenticate_token(token),
                Err(TeamLoomError::Unauthorized(_))
            )
        {
            return Err(TeamLoomError::InvalidInput(
                "use a distinct, nonempty repository token".into(),
            ));
        }
        self.repository_token_digest = Some(sha256_hex(token.as_bytes()));
        Ok(self)
    }

    /// Test a reporting token without granting it normal API or operator access.
    pub fn is_repository_token(&self, token: &str) -> bool {
        self.repository_token_digest
            .as_ref()
            .is_some_and(|digest| *digest == sha256_hex(token.trim().as_bytes()))
    }

    /// Authorize a head, CI or repository outcome report and attribute its audit record.
    pub fn repository_reporter(&self, token: &str) -> Result<Self, TeamLoomError> {
        let adapter = self.is_repository_token(token);
        let operator = !adapter && self.authenticate_token(token)?.is_operator;
        if !repository::repository_authorized(
            self.repository_token_digest.is_some(),
            adapter,
            operator,
        ) {
            return Err(TeamLoomError::Forbidden(
                "repository reporter credential required".into(),
            ));
        }
        Ok(Self {
            repository_actor: if adapter {
                "repository-adapter"
            } else {
                "operator"
            },
            ..self.clone()
        })
    }

    /// Require an explicit epoch pin on HTTP operator mutations.
    #[must_use]
    pub fn require_operator_epoch(mut self, required: bool) -> Self {
        self.require_operator_epoch = required;
        self
    }

    /// Whether the HTTP operator must submit an epoch pin.
    pub fn operator_epoch_required(&self) -> bool {
        self.require_operator_epoch
    }

    /// Scope a handle to one request. The connection is shared; the pin never leaks to other callers.
    #[must_use]
    pub fn with_expected_epoch(&self, expected: u64) -> Self {
        Self {
            expected_epoch: Some(expected),
            ..self.clone()
        }
    }

    /// Attribute actions to the authenticated request, including operators acting for a seat.
    /// The identity is local to this handle. It does not confer any permissions.
    #[must_use]
    pub fn with_audit_caller(&self, caller: &AuthenticatedCaller) -> Self {
        let actor = caller.bound_team_name.as_deref().unwrap_or("operator");
        Self {
            audit_actor: Some(actor.to_owned()),
            ..self.clone()
        }
    }

    fn transaction<'a>(&self, conn: &'a Connection) -> Result<Transaction<'a>, TeamLoomError> {
        let Some(expected) = self.expected_epoch else {
            return Ok(conn.unchecked_transaction()?);
        };
        // Reserve the write before reading the epoch, including against other WAL connections.
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        check_mutation_epoch(expected, Self::leader_epoch(&tx)?)
            .map_err(TeamLoomError::SeatViolation)?;
        Ok(tx)
    }

    fn leader_epoch(conn: &Connection) -> Result<u64, TeamLoomError> {
        let epoch: i64 = conn.query_row("SELECT leader_epoch FROM meta WHERE id = 1", [], |r| {
            r.get(0)
        })?;
        u64::try_from(epoch).map_err(|_| TeamLoomError::Storage("negative leader epoch".into()))
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, TeamLoomError> {
        self.conn
            .lock()
            .map_err(|_| TeamLoomError::Storage("sqlite mutex poisoned".to_string()))
    }

    fn init_schema(&self, operator_token: Option<&str>) -> Result<(), TeamLoomError> {
        let conn = self.lock_conn()?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                leader_epoch INTEGER NOT NULL,
                operator_token_sha256 TEXT NOT NULL,
                project_points INTEGER NOT NULL,
                project_mode TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS teams (
                team_num INTEGER PRIMARY KEY AUTOINCREMENT,
                team_name TEXT NOT NULL UNIQUE,
                role TEXT NOT NULL,
                host TEXT NOT NULL,
                client TEXT NOT NULL,
                session_id TEXT,
                pane_id TEXT,
                worktree TEXT,
                state TEXT NOT NULL,
                quota_until_ms INTEGER,
                quota_parse_failed INTEGER NOT NULL DEFAULT 0,
                epoch INTEGER NOT NULL,
                seat_token_sha256 TEXT,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS a2a_messages (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                msg_id TEXT NOT NULL UNIQUE,
                thread_id TEXT NOT NULL,
                in_reply_to TEXT,
                from_team TEXT NOT NULL,
                target_kind TEXT NOT NULL,
                target_value TEXT NOT NULL,
                kind TEXT NOT NULL,
                idempotency_key TEXT,
                subject TEXT NOT NULL,
                body_en TEXT NOT NULL,
                attachments_json TEXT NOT NULL,
                envelope_sha256 TEXT NOT NULL,
                payload_hash_u64 TEXT NOT NULL,
                status TEXT NOT NULL,
                durably_settled INTEGER NOT NULL DEFAULT 0,
                lease_until_ms INTEGER,
                expires_ms INTEGER NOT NULL,
                wake_pending INTEGER NOT NULL DEFAULT 0,
                replied_msg_id TEXT,
                created_ms INTEGER NOT NULL,
                acked_ms INTEGER,
                UNIQUE(from_team, idempotency_key)
            );
            CREATE TABLE IF NOT EXISTS merge_permit (
                slot INTEGER PRIMARY KEY CHECK(slot = 1), pr INTEGER NOT NULL, head TEXT NOT NULL,
                base TEXT NOT NULL, patch TEXT NOT NULL, attempt TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS pending_wakes ON a2a_messages(target_kind, target_value, seq)
                WHERE wake_pending = 1 AND durably_settled = 0;
            CREATE TABLE IF NOT EXISTS wake_claims (
                msg_id TEXT NOT NULL REFERENCES a2a_messages(msg_id),
                team_name TEXT NOT NULL,
                session_id TEXT NOT NULL,
                PRIMARY KEY(msg_id, team_name, session_id)
            );
            CREATE TABLE IF NOT EXISTS stream_retries (
                team_name TEXT NOT NULL,
                session_id TEXT NOT NULL,
                attempts INTEGER NOT NULL,
                latched INTEGER NOT NULL,
                PRIMARY KEY(team_name, session_id)
            );
            CREATE TABLE IF NOT EXISTS pr_circuits (
                pr_number INTEGER PRIMARY KEY,
                owner_team_num INTEGER NOT NULL,
                owner_team TEXT NOT NULL,
                head_sha TEXT NOT NULL,
                base_sha TEXT NOT NULL,
                patch_hash TEXT NOT NULL,
                head_id TEXT NOT NULL,
                base_id TEXT NOT NULL,
                patch_id TEXT NOT NULL,
                objection_count INTEGER NOT NULL,
                round_has_objection INTEGER NOT NULL,
                max_objections INTEGER NOT NULL,
                judge_grants_used INTEGER NOT NULL,
                max_judge_grants INTEGER NOT NULL,
                status TEXT NOT NULL,
                ci_state TEXT NOT NULL,
                verifier_team_num INTEGER,
                verifier_team TEXT,
                verifier_verdict TEXT NOT NULL,
                delivery_team_num INTEGER,
                delivery_team TEXT,
                delivery_verdict TEXT NOT NULL,
                override_objection_granted INTEGER,
                residual_accepted_patch_id TEXT,
                residual_accepted_patch_hash TEXT,
                merge_commit_sha TEXT,
                merge_commit_id TEXT,
                merge_conformity TEXT,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS pr_review_reports (
                seq INTEGER PRIMARY KEY,
                report_sha256 TEXT UNIQUE,
                pr_number INTEGER NOT NULL,
                patch_hash TEXT NOT NULL,
                is_delivery INTEGER NOT NULL,
                reviewer_team TEXT NOT NULL,
                verdict TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS reviews_by_patch
                ON pr_review_reports(pr_number, patch_hash, is_delivery, seq);
            -- Carry forward pre-ledger objections without inventing a report or an approval.
            INSERT INTO pr_review_reports(pr_number, patch_hash, is_delivery, reviewer_team, verdict)
                SELECT p.pr_number, p.patch_hash, gate,
                       CASE gate WHEN 0 THEN p.verifier_team ELSE p.delivery_team END, 'hold'
                FROM pr_circuits p CROSS JOIN (SELECT 0 AS gate UNION ALL SELECT 1)
                WHERE (CASE gate WHEN 0 THEN p.verifier_verdict ELSE p.delivery_verdict END)='hold'
                  AND NOT EXISTS (SELECT 1 FROM pr_review_reports r
                      WHERE r.pr_number=p.pr_number AND r.patch_hash=p.patch_hash
                      AND r.is_delivery=gate);
            CREATE TABLE IF NOT EXISTS pr_repository_heads (
                pr_number INTEGER PRIMARY KEY REFERENCES pr_circuits(pr_number),
                head_sha TEXT NOT NULL, base_sha TEXT NOT NULL, patch_hash TEXT NOT NULL,
                source TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS pr_review_assignments (
                pr_number INTEGER PRIMARY KEY REFERENCES pr_circuits(pr_number),
                verifier_team_num INTEGER NOT NULL, delivery_team_num INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS harness_laws (
                law_id TEXT PRIMARY KEY,
                version INTEGER NOT NULL,
                title TEXT NOT NULL,
                body_en TEXT NOT NULL,
                header_ratifier TEXT NOT NULL,
                pair_ratifier TEXT NOT NULL,
                ratified_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS teamwork_runs (
                run_id TEXT PRIMARY KEY,
                scope TEXT NOT NULL,
                mode TEXT NOT NULL,
                state TEXT NOT NULL,
                spec_json TEXT NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS durable_tasks (
                task_id TEXT PRIMARY KEY,
                owner_team TEXT NOT NULL,
                status TEXT NOT NULL,
                restarts INTEGER NOT NULL,
                restart_limit INTEGER NOT NULL,
                wait_policy TEXT,
                wait_signals_json TEXT NOT NULL,
                wait_until_ms INTEGER,
                last_wake_kind TEXT NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS durable_signals (
                task_id TEXT NOT NULL,
                signal_name TEXT NOT NULL,
                signal_key TEXT NOT NULL,
                slot_state TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                value_hash_u64 TEXT NOT NULL,
                updated_ms INTEGER NOT NULL,
                PRIMARY KEY(task_id, signal_name, signal_key)
            );
            CREATE TABLE IF NOT EXISTS durable_journal (
                task_id TEXT NOT NULL,
                call_key TEXT NOT NULL,
                args_hash_u64 TEXT NOT NULL,
                result_json TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                PRIMARY KEY(task_id, call_key)
            );
            CREATE TABLE IF NOT EXISTS kanban_sprints (
                scope TEXT PRIMARY KEY,
                version INTEGER NOT NULL,
                sprint_json TEXT NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS kanban_projects (
                project_id TEXT PRIMARY KEY,
                frozen INTEGER NOT NULL CHECK (frozen IN (0, 1))
            );
            CREATE TABLE IF NOT EXISTS kanban_project_scopes (
                scope TEXT PRIMARY KEY REFERENCES kanban_sprints(scope),
                project_id TEXT NOT NULL REFERENCES kanban_projects(project_id)
            );
            CREATE TABLE IF NOT EXISTS symphony_pools (
                pool_num INTEGER PRIMARY KEY,
                pool_id TEXT NOT NULL UNIQUE,
                is_review_pool INTEGER NOT NULL,
                budget_cap_ms INTEGER NOT NULL,
                used_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS symphony_issues (
                issue_id TEXT PRIMARY KEY,
                item_json TEXT NOT NULL,
                updated_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS browser_pairings (
                code_12hex TEXT PRIMARY KEY,
                approved INTEGER NOT NULL DEFAULT 0,
                session_token_sha256 TEXT,
                expires_ms INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS pending_law_consents (
                law_id TEXT NOT NULL,
                version INTEGER NOT NULL,
                payload_sha256 TEXT NOT NULL,
                seat_role TEXT NOT NULL,
                seat_team TEXT NOT NULL,
                consented_ms INTEGER NOT NULL,
                PRIMARY KEY(law_id, version, seat_role)
            );
            CREATE TABLE IF NOT EXISTS audit_events (
                event_seq INTEGER PRIMARY KEY AUTOINCREMENT,
                category TEXT NOT NULL,
                actor TEXT NOT NULL,
                subject TEXT NOT NULL,
                detail_json TEXT NOT NULL,
                created_ms INTEGER NOT NULL,
                prev_hash TEXT NOT NULL DEFAULT '',
                event_hash TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS audit_by_subject ON audit_events(category, subject);",
        )?;
        let _ = conn.execute(
            "ALTER TABLE audit_events ADD COLUMN prev_hash TEXT NOT NULL DEFAULT ''",
            [],
        );
        let _ = conn.execute(
            "ALTER TABLE audit_events ADD COLUMN event_hash TEXT NOT NULL DEFAULT ''",
            [],
        );
        Self::verify_audit_hash_chain_tx(&conn)?;

        let op_hash = operator_token
            .filter(|t| !t.is_empty())
            .map(|t| sha256_hex(t.as_bytes()))
            .unwrap_or_default();
        let exists: Option<i64> = conn
            .query_row("SELECT id FROM meta WHERE id = 1", [], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            conn.execute(
                "INSERT INTO meta (id, leader_epoch, operator_token_sha256, project_points, project_mode)
                 VALUES (1, 1, ?1, 0, 'active_build')",
                params![op_hash],
            )?;
        } else if !op_hash.is_empty() {
            conn.execute(
                "UPDATE meta SET operator_token_sha256 = ?1 WHERE id = 1 AND operator_token_sha256 = ''",
                params![op_hash],
            )?;
        }
        Ok(())
    }

    fn verify_audit_hash_chain_tx(conn: &Connection) -> Result<(), TeamLoomError> {
        let mut stmt = conn.prepare(
            "SELECT category, actor, subject, detail_json, created_ms, prev_hash, event_hash
             FROM audit_events ORDER BY event_seq ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let cat: String = r.get(0)?;
            let act: String = r.get(1)?;
            let sub: String = r.get(2)?;
            let det: String = r.get(3)?;
            let ms: i64 = r.get(4)?;
            let prev: String = r.get(5)?;
            let eh: String = r.get(6)?;
            Ok((cat, act, sub, det, ms, prev, eh))
        })?;
        let mut expected_prev = String::new();
        for row in rows {
            let (cat, act, sub, det, ms, prev, eh) = row?;
            if eh.is_empty() && expected_prev.is_empty() {
                // Legacy pre-chain rows before migration.
                continue;
            }
            if prev != expected_prev {
                return Err(TeamLoomError::Conflict(
                    "tampered audit_events history detected: broken prev_hash link".to_string(),
                ));
            }
            let calc = sha256_hex(format!("{prev}\n{cat}\n{act}\n{sub}\n{det}\n{ms}").as_bytes());
            if eh != calc {
                return Err(TeamLoomError::Conflict(
                    "tampered audit_events history detected: event_hash mismatch".to_string(),
                ));
            }
            expected_prev = eh;
        }
        Ok(())
    }

    fn append_action_tx(
        &self,
        conn: &Connection,
        category: &str,
        fallback_actor: &str,
        subject: &str,
        detail: serde_json::Value,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        fn label(id: &str) -> &str {
            if detect_secret_pattern(id).is_some() {
                "[redacted]"
            } else {
                id
            }
        }
        Self::append_audit_tx(
            conn,
            category,
            label(self.audit_actor.as_deref().unwrap_or(fallback_actor)),
            label(subject),
            detail,
            now_ms,
        )
    }

    fn append_audit_tx(
        conn: &Connection,
        category: &str,
        actor: &str,
        subject: &str,
        detail: serde_json::Value,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        let prev_hash: String = conn
            .query_row(
                "SELECT event_hash FROM audit_events ORDER BY event_seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let det_str = serde_json::to_string(&detail).unwrap_or_else(|_| "{}".to_string());
        let ms_i = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let event_hash = sha256_hex(
            format!("{prev_hash}\n{category}\n{actor}\n{subject}\n{det_str}\n{ms_i}").as_bytes(),
        );
        conn.execute(
            "INSERT INTO audit_events (category, actor, subject, detail_json, created_ms, prev_hash, event_hash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                category,
                actor,
                subject,
                det_str,
                ms_i,
                prev_hash,
                event_hash,
            ],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Authentication & Per-Seat Credential Verification (`T5`, `T6`, `T7`)
    // -------------------------------------------------------------------------

    /// Resolve a raw Bearer token to an `AuthenticatedCaller`.
    pub fn authenticate_token(
        &self,
        raw_token: &str,
    ) -> Result<AuthenticatedCaller, TeamLoomError> {
        if raw_token.trim().is_empty() {
            return Err(TeamLoomError::Unauthorized(
                "empty bearer token".to_string(),
            ));
        }
        let digest = sha256_hex(raw_token.as_bytes());
        let conn = self.lock_conn()?;
        let op_hash: String = conn.query_row(
            "SELECT operator_token_sha256 FROM meta WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        if !op_hash.is_empty() && digest == op_hash {
            return Ok(AuthenticatedCaller {
                is_operator: true,
                bound_team_num: None,
                bound_team_name: None,
                bound_role: None,
            });
        }
        let seat_row: Option<(u32, String, String)> = conn
            .query_row(
                "SELECT team_num, team_name, role FROM teams WHERE seat_token_sha256 = ?1",
                params![digest],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((team_num, team_name, role_str)) = seat_row else {
            return Err(TeamLoomError::Unauthorized(
                "unrecognized bearer credential".to_string(),
            ));
        };
        Ok(AuthenticatedCaller {
            is_operator: false,
            bound_team_num: Some(team_num),
            bound_team_name: Some(team_name),
            bound_role: Some(parse_actor_role(&role_str)?),
        })
    }

    /// Enforce Verus-verified `verify_seat_credential` so a seat token cannot impersonate another team or Operator.
    pub fn verify_caller_claims(
        &self,
        caller: &AuthenticatedCaller,
        claimed_team_num: u32,
        claimed_role: ActorRole,
    ) -> Result<(), TeamLoomError> {
        verify_seat_credential(
            caller.bound_team_num,
            caller.is_operator,
            claimed_team_num,
            claimed_role,
        )
        .map_err(TeamLoomError::SeatViolation)?;
        if !caller.is_operator && caller.bound_role != Some(claimed_role) {
            return Err(TeamLoomError::Forbidden(
                "claimed role does not match authenticated seat's live role".to_string(),
            ));
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Swarm Seats, Quota Cooldowns (`C18`), and Fenced Handoffs (`C16`, `T7`)
    // -------------------------------------------------------------------------

    /// Register or update a team daemon seat while enforcing single active `pm-header`/`pm-pair`
    /// exclusivity and monotonic fencing epochs (`C16a`, `C16b`, `T7`).
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_seat(
        &self,
        team_name: &str,
        role_str: &str,
        host: &str,
        client: &str,
        session_id: Option<&str>,
        pane_id: Option<&str>,
        worktree: Option<&str>,
        state_str: &str,
        quota_until_iso_or_ms: Option<&str>,
        candidate_epoch: Option<u64>,
        seat_token: Option<&str>,
        now_ms: u64,
    ) -> Result<SeatRecord, TeamLoomError> {
        validate_identifier("team_name", team_name)?;
        validate_identifier("host", host)?;
        validate_identifier("client", client)?;
        if let Some(sid) = session_id {
            validate_identifier("session_id", sid)?;
        }
        if let Some(pid) = pane_id {
            validate_identifier("pane_id", pid)?;
        }

        let role = parse_actor_role(role_str)?;
        if role == ActorRole::Operator {
            return Err(TeamLoomError::InvalidInput(
                "operator is a human credential, not a daemon seat".to_string(),
            ));
        }
        let state = parse_seat_state(state_str)?;
        let (quota_until_ms, quota_parse_failed) =
            parse_optional_quota_timestamp(quota_until_iso_or_ms);

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let leader_epoch = Self::leader_epoch(&tx)?;

        let existing_row: Option<(u32, u64, Option<i64>, i32, String)> = tx
            .query_row(
                "SELECT team_num, epoch, quota_until_ms, quota_parse_failed, state FROM teams WHERE team_name = ?1",
                params![team_name],
                |r| {
                    let n: u32 = r.get(0)?;
                    let e: i64 = r.get(1)?;
                    let qm: Option<i64> = r.get(2)?;
                    let qf: i32 = r.get(3)?;
                    let st_s: String = r.get(4)?;
                    Ok((n, u64::try_from(e).unwrap_or(1), qm, qf, st_s))
                },
            )
            .optional()?;

        let existing_num = existing_row.as_ref().map(|(n, e, _, _, _)| (*n, *e));
        let (eff_q_ms, eff_q_fail) = if quota_until_iso_or_ms.is_some() {
            (quota_until_ms, quota_parse_failed)
        } else if let Some((_, _, old_qm, old_qf, ref old_st)) = existing_row {
            if old_st == format_seat_state(state) {
                (old_qm.and_then(|v| u64::try_from(v).ok()), old_qf != 0)
            } else {
                (None, false)
            }
        } else {
            (quota_until_ms, quota_parse_failed)
        };

        let provisional_num = existing_num.map_or(u32::MAX - 1, |(n, _)| n);
        let eff_epoch =
            candidate_epoch.unwrap_or_else(|| existing_num.map_or(leader_epoch, |(_, e)| e));

        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?;
        let active_pair = Self::active_role_holder_tx(&tx, "pm-pair", now_ms)?;
        let eff_state = effective_seat_state(state, eff_q_ms, eff_q_fail, now_ms);
        let candidate_active = !matches!(eff_state, SeatState::Paused | SeatState::Retired);

        validate_seat_upsert(
            active_header,
            active_pair,
            leader_epoch,
            provisional_num,
            role,
            candidate_active,
            eff_epoch,
        )
        .map_err(TeamLoomError::SeatViolation)?;

        if seat_token.is_some_and(|token| self.is_repository_token(token)) {
            return Err(TeamLoomError::Conflict(
                "the repository credential cannot identify a seat".into(),
            ));
        }
        let token_hash = seat_token
            .filter(|s| !s.is_empty())
            .map(|s| sha256_hex(s.as_bytes()));

        if existing_num.is_some() {
            tx.execute(
                "UPDATE teams
                 SET role = ?1, host = ?2, client = ?3, session_id = COALESCE(?4, session_id),
                     pane_id = COALESCE(?5, pane_id), worktree = COALESCE(?6, worktree),
                     state = ?7, quota_until_ms = ?8, quota_parse_failed = ?9,
                     epoch = ?10, seat_token_sha256 = COALESCE(?11, seat_token_sha256),
                     updated_ms = ?12
                 WHERE team_name = ?13",
                params![
                    format_actor_role(role),
                    host,
                    client,
                    session_id,
                    pane_id,
                    worktree,
                    format_seat_state(state),
                    eff_q_ms.and_then(|v| i64::try_from(v).ok()),
                    i32::from(eff_q_fail),
                    i64::try_from(eff_epoch).unwrap_or(i64::MAX),
                    token_hash,
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                    team_name,
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO teams (
                    team_name, role, host, client, session_id, pane_id, worktree,
                    state, quota_until_ms, quota_parse_failed, epoch, seat_token_sha256, updated_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    team_name,
                    format_actor_role(role),
                    host,
                    client,
                    session_id,
                    pane_id,
                    worktree,
                    format_seat_state(state),
                    quota_until_ms.and_then(|v| i64::try_from(v).ok()),
                    i32::from(quota_parse_failed),
                    i64::try_from(eff_epoch).unwrap_or(i64::MAX),
                    token_hash,
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                ],
            )?;
        }

        Self::append_audit_tx(
            &tx,
            "seat",
            team_name,
            team_name,
            serde_json::json!({
                "action": "upsert_seat",
                "role": format_actor_role(role),
                "state": format_seat_state(eff_state),
                "epoch": eff_epoch,
            }),
            now_ms,
        )?;
        let rec = Self::load_seat_tx(&tx, team_name, now_ms)?;
        tx.commit()?;
        Ok(rec)
    }

    /// List all registered seats with `QuotaCooldown` automatically normalized at `now_ms` (`C18`).
    pub fn list_seats(&self, now_ms: u64) -> Result<Vec<SeatRecord>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT team_num, team_name, role, host, client, session_id, pane_id, worktree,
                    state, quota_until_ms, quota_parse_failed, epoch, updated_ms
             FROM teams ORDER BY team_num ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let raw_state: String = r.get(8)?;
            let q_ms: Option<i64> = r.get(9)?;
            let q_fail: i32 = r.get(10)?;
            let epoch_i: i64 = r.get(11)?;
            let upd_i: i64 = r.get(12)?;
            let parsed_state = parse_seat_state(&raw_state).unwrap_or(SeatState::Idle);
            let q_u64 = q_ms.and_then(|v| u64::try_from(v).ok());
            let eff = effective_seat_state(parsed_state, q_u64, q_fail != 0, now_ms);
            Ok(SeatRecord {
                team_num: r.get(0)?,
                team_name: r.get(1)?,
                role: r.get(2)?,
                host: r.get(3)?,
                client: r.get(4)?,
                session_id: r.get(5)?,
                pane_id: r.get(6)?,
                worktree: r.get(7)?,
                state: format_seat_state(eff).to_string(),
                quota_until_ms: q_u64,
                epoch: u64::try_from(epoch_i).unwrap_or(1),
                updated_ms: u64::try_from(upd_i).unwrap_or(0),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Execute an atomic, fenced `pm-header` or `pm-pair` handoff (`C16`, `N3`, `N4`, `I4`, `I5`, `T7`).
    pub fn handoff_pm_role(
        &self,
        handoff_is_header: bool,
        initiator_team: Option<&str>,
        initiator_is_operator: bool,
        from_team: &str,
        to_team: &str,
        now_ms: u64,
    ) -> Result<u64, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let leader_epoch = Self::leader_epoch(&tx)?;

        let from_snap = Self::load_seat_snapshot_tx(&tx, from_team)?;
        let to_snap = Self::load_seat_snapshot_tx(&tx, to_team)?;

        let (init_num, init_role) = if initiator_is_operator {
            (0, ActorRole::Operator)
        } else {
            let Some(init_name) = initiator_team else {
                return Err(TeamLoomError::Unauthorized(
                    "missing handoff initiator identity".to_string(),
                ));
            };
            let snap = Self::load_seat_snapshot_tx(&tx, init_name)?;
            (snap.team_id, snap.role)
        };

        let tr = step_role_handoff(
            handoff_is_header,
            init_num,
            init_role,
            from_snap,
            to_snap,
            leader_epoch,
            now_ms,
        )
        .map_err(TeamLoomError::SeatViolation)?;

        tx.execute(
            "UPDATE meta SET leader_epoch = ?1 WHERE id = 1",
            params![i64::try_from(tr.new_leader_epoch).unwrap_or(i64::MAX)],
        )?;
        tx.execute(
            "UPDATE teams SET role = ?1, state = ?2, updated_ms = ?3 WHERE team_num = ?4",
            params![
                format_actor_role(tr.outgoing_new_role),
                format_seat_state(tr.outgoing_new_state),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
                from_snap.team_id,
            ],
        )?;
        tx.execute(
            "UPDATE teams SET role = ?1, state = ?2, epoch = ?3, updated_ms = ?4 WHERE team_num = ?5",
            params![
                format_actor_role(tr.incoming_new_role),
                format_seat_state(tr.incoming_new_state),
                i64::try_from(tr.new_leader_epoch).unwrap_or(i64::MAX),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
                to_snap.team_id,
            ],
        )?;

        // T6: Pending law signatures lapse whenever either PM seat changes hands!
        tx.execute("DELETE FROM pending_law_consents", [])?;

        Self::append_audit_tx(
            &tx,
            "seat",
            if initiator_is_operator {
                "operator"
            } else {
                initiator_team.unwrap_or_default()
            },
            to_team,
            serde_json::json!({
                "action": "handoff_pm_role",
                "role": if handoff_is_header { "pm-header" } else { "pm-pair" },
                "from": from_team,
                "to": to_team,
                "new_leader_epoch": tr.new_leader_epoch,
            }),
            now_ms,
        )?;
        tx.commit()?;
        Ok(tr.new_leader_epoch)
    }

    /// Select a non-quota-blocked reviewer route (`LAW-02`).
    pub fn route_reviewer(
        &self,
        primary_blocked: bool,
        claude_blocked: bool,
        agy_blocked: bool,
    ) -> Result<ReviewerRoute, TeamLoomError> {
        select_reviewer_route(primary_blocked, claude_blocked, agy_blocked)
            .map_err(TeamLoomError::SeatViolation)
    }

    // -------------------------------------------------------------------------
    // Shared Workspace Artifact Sync & Immutability (`C15`)
    // -------------------------------------------------------------------------

    /// Atomically store an artifact under `shared_dir` with path confinement and SHA-256 immutability (`C15`).
    pub fn put_shared_artifact(
        &self,
        rel_path: &str,
        content: &[u8],
    ) -> Result<AttachmentRef, TeamLoomError> {
        validate_shared_rel_path(rel_path)?;
        if let Some(secret_kind) = detect_secret_pattern(&String::from_utf8_lossy(content)) {
            return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                "shared artifact '{rel_path}' contains forbidden credential/secret pattern ({secret_kind})"
            )));
        }
        let full_path = self.shared_dir.join(rel_path);
        let digest_hex = sha256_hex(content);
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        if full_path.exists() {
            let existing = fs::read(&full_path)?;
            if !verify_sha256_match(&digest_hex, &existing) {
                return Err(TeamLoomError::Conflict(format!(
                    "immutable shared artifact '{rel_path}' already exists with a different SHA-256"
                )));
            }
            return Ok(AttachmentRef {
                name: rel_path.to_string(),
                schema: "application/octet-stream".to_string(),
                rel_path: rel_path.to_string(),
                sha256: digest_hex,
                bytes: u64::try_from(content.len()).unwrap_or(0),
            });
        }
        // Fail before publishing if the audit append fails. A filesystem error rolls it back.
        self.append_action_tx(
            &tx,
            "artifact",
            "sdk",
            &sha256_hex(rel_path.as_bytes()),
            serde_json::json!({"action": "put_shared_artifact", "bytes": content.len()}),
            now_epoch_ms(),
        )?;
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = full_path.with_extension(format!("tmp.{}", Uuid::new_v4()));
        fs::write(&tmp_path, content)?;
        fs::rename(&tmp_path, &full_path)?;
        tx.commit()?;
        Ok(AttachmentRef {
            name: rel_path.to_string(),
            schema: "application/octet-stream".to_string(),
            rel_path: rel_path.to_string(),
            sha256: digest_hex,
            bytes: u64::try_from(content.len()).unwrap_or(0),
        })
    }

    /// Read a confined shared artifact, optionally verifying its expected SHA-256 (`C15`).
    pub fn get_shared_artifact(
        &self,
        rel_path: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Vec<u8>, TeamLoomError> {
        validate_shared_rel_path(rel_path)?;
        let full_path = self.shared_dir.join(rel_path);
        if !full_path.exists() {
            return Err(TeamLoomError::NotFound(format!(
                "shared artifact '{rel_path}' not found"
            )));
        }
        let bytes = fs::read(&full_path)?;
        if let Some(exp) = expected_sha256 {
            if !verify_sha256_match(exp, &bytes) {
                return Err(TeamLoomError::Conflict(format!(
                    "shared artifact '{rel_path}' failed SHA-256 immutability verification"
                )));
            }
        }
        Ok(bytes)
    }

    // -------------------------------------------------------------------------
    // Duplex Hybrid-A2A-Queue (`C8..C15`, `N1`, `N5..N7`, `I2`, `I12`)
    // -------------------------------------------------------------------------

    /// Enqueue a Duplex A2A envelope with English-only + secret guards, sender-scoped idempotency,
    /// attachment digest verification (`C15`), and role-seat or direct-team addressing (`N1`, `N5`).
    pub fn send_a2a(
        &self,
        req: SendA2aRequest,
        now_ms: u64,
    ) -> Result<A2aMessageRecord, TeamLoomError> {
        validate_identifier("from_team", &req.from_team)?;
        let msg_kind = parse_a2a_kind(&req.kind)?;
        if let Some(idem) = &req.idempotency_key {
            validate_identifier("idempotency_key", idem)?;
        }
        if let Some(parent_id) = &req.in_reply_to {
            validate_identifier("in_reply_to", parent_id)?;
        }
        validate_english_a2a_text("subject", &req.subject, false)?;
        validate_english_a2a_text("body_en", &req.body_en, true)?;

        let (target_kind, target_value) = match (&req.to_team, &req.to_role_seat) {
            (Some(team), None) => {
                validate_identifier("to_team", team)?;
                ("team".to_string(), team.clone())
            }
            (None, Some(role_s)) => {
                let r = parse_actor_role(role_s)?;
                if !matches!(r, ActorRole::PmHeader | ActorRole::PmPair) {
                    return Err(TeamLoomError::InvalidInput(
                        "to_role_seat must be 'pm-header' or 'pm-pair'".to_string(),
                    ));
                }
                ("role".to_string(), format_actor_role(r).to_string())
            }
            _ => {
                return Err(TeamLoomError::InvalidInput(
                    "specify exactly one of to_team or to_role_seat".to_string(),
                ));
            }
        };

        for att in &req.attachments {
            validate_identifier("attachment.name", &att.name)?;
            validate_shared_rel_path(&att.rel_path)?;
            let bytes = self.get_shared_artifact(&att.rel_path, Some(&att.sha256))?;
            if u64::try_from(bytes.len()).unwrap_or(0) != att.bytes {
                return Err(TeamLoomError::Conflict(format!(
                    "attachment '{}' byte length mismatch",
                    att.rel_path
                )));
            }
        }

        let attachments_json = serde_json::to_string(&req.attachments)
            .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
        let canonical_payload = serde_json::json!({
            "from": req.from_team,
            "target_kind": target_kind,
            "target_value": target_value,
            "kind": format_a2a_kind(msg_kind),
            "in_reply_to": req.in_reply_to,
            "subject": req.subject,
            "body_en": req.body_en,
            "attachments": req.attachments,
        });
        let canonical_bytes = serde_json::to_vec(&canonical_payload)
            .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
        let envelope_sha256 = sha256_hex(&canonical_bytes);
        let payload_hash_u64 = nonzero_digest_u64(&canonical_bytes);

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let sender_snap = Self::load_seat_snapshot_tx(&tx, &req.from_team)?;
        if target_kind == "team" {
            let _ = Self::load_seat_snapshot_tx(&tx, &target_value)?;
        }

        if let Some(idem_key) = &req.idempotency_key {
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT msg_id, payload_hash_u64 FROM a2a_messages
                     WHERE from_team = ?1 AND idempotency_key = ?2",
                    params![req.from_team, idem_key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let existing_hash = existing.as_ref().and_then(|(_, h)| h.parse::<u64>().ok());
            match resolve_idempotency(existing_hash, payload_hash_u64) {
                IdempotencyOutcome::FreshInsert => {}
                IdempotencyOutcome::DeduplicatedExisting => {
                    if let Some((existing_msg_id, _)) = existing {
                        let rec = Self::load_a2a_by_id_tx(&tx, &existing_msg_id)?;
                        tx.commit()?;
                        return Ok(rec);
                    }
                }
                IdempotencyOutcome::ConflictPayloadMismatch => {
                    return Err(TeamLoomError::Conflict(format!(
                        "idempotency key '{idem_key}' reused by '{}' with mismatched payload",
                        req.from_team
                    )));
                }
            }
        }

        let msg_id = Uuid::new_v4().to_string();
        let mut thread_id = msg_id.clone();

        if let Some(parent_id) = &req.in_reply_to {
            let parent = Self::load_a2a_by_id_tx(&tx, parent_id)?;
            thread_id = parent.thread_id.clone();
            let parent_kind = parse_a2a_kind(&parent.kind)?;
            let parent_target = Self::resolve_envelope_target_tx(&tx, &parent)?;
            let active_for_role =
                Self::is_active_role_holder_tx(&tx, sender_snap.team_id, sender_snap.role, now_ms)?;
            let (settles_parent, is_substantive) = evaluate_reply_settlement(
                parent_target,
                parent_kind,
                sender_snap.team_id,
                sender_snap.role,
                active_for_role,
                msg_kind,
            );
            if settles_parent {
                tx.execute(
                    "UPDATE a2a_messages
                     SET status = 'acked', durably_settled = 1, acked_ms = COALESCE(acked_ms, ?1),
                         replied_msg_id = CASE WHEN ?2 != 0 THEN ?3 ELSE replied_msg_id END
                     WHERE msg_id = ?4",
                    params![
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                        i32::from(is_substantive),
                        msg_id,
                        parent_id,
                    ],
                )?;
            }
        }

        let ttl = if req.ttl_ms == 0 {
            86_400_000
        } else {
            req.ttl_ms
        };
        let expires_ms = now_ms.saturating_add(ttl);

        tx.execute(
            "INSERT INTO a2a_messages (
                msg_id, thread_id, in_reply_to, from_team, target_kind, target_value, kind,
                idempotency_key, subject, body_en, attachments_json, envelope_sha256,
                payload_hash_u64, status, durably_settled, lease_until_ms, expires_ms,
                wake_pending, created_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'queued', 0, NULL, ?14, ?15, ?16)",
            params![
                msg_id,
                thread_id,
                req.in_reply_to,
                req.from_team,
                target_kind,
                target_value,
                format_a2a_kind(msg_kind),
                req.idempotency_key,
                req.subject,
                req.body_en,
                attachments_json,
                envelope_sha256,
                payload_hash_u64.to_string(),
                i64::try_from(expires_ms).unwrap_or(i64::MAX),
                i32::from(req.request_wake),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;

        Self::append_audit_tx(
            &tx,
            "a2a",
            &req.from_team,
            &msg_id,
            serde_json::json!({
                "action": "send_a2a",
                "target_kind": target_kind,
                "target_value": target_value,
                "kind": format_a2a_kind(msg_kind),
            }),
            now_ms,
        )?;
        let rec = Self::load_a2a_by_id_tx(&tx, &msg_id)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Pull inbox messages for `team_name` (including seat-addressed messages when `team_name`
    /// currently holds `pm-header` or `pm-pair`!), optionally leasing unread items for `lease_ms` (`C10`, `C12`, `N5`).
    pub fn pull_inbox(
        &self,
        team_name: &str,
        unread_only: bool,
        lease_ms: Option<u64>,
        limit: usize,
        now_ms: u64,
    ) -> Result<Vec<A2aMessageRecord>, TeamLoomError> {
        validate_identifier("team_name", team_name)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let snap = Self::load_seat_snapshot_tx(&tx, team_name)?;
        let active_role_str = if matches!(snap.role, ActorRole::PmHeader | ActorRole::PmPair)
            && Self::is_active_role_holder_tx(&tx, snap.team_id, snap.role, now_ms)?
        {
            Some(format_actor_role(snap.role).to_string())
        } else {
            None
        };

        let mut stmt = tx.prepare(
            "SELECT msg_id FROM a2a_messages
             WHERE (target_kind = 'team' AND target_value = ?1)
                OR (?2 IS NOT NULL AND target_kind = 'role' AND target_value = ?2)
             ORDER BY seq ASC",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![team_name, active_role_str], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut out = Vec::new();
        for id in ids {
            if out.len() >= limit.max(1) {
                break;
            }
            let rec = Self::load_a2a_by_id_tx(&tx, &id)?;
            if unread_only {
                let st = parse_message_status(&rec.status);
                let visible = is_visible_in_unread_inbox(
                    st,
                    rec.durably_settled,
                    rec.expires_ms,
                    rec.lease_until_ms,
                    now_ms,
                );
                if !visible {
                    continue;
                }
                if let Some(lms) = lease_ms.filter(|v| *v > 0).map(|v| v.min(3_600_000)) {
                    let until = now_ms.saturating_add(lms);
                    tx.execute(
                        "UPDATE a2a_messages
                         SET status = 'delivered', lease_until_ms = ?1
                         WHERE msg_id = ?2",
                        params![i64::try_from(until).unwrap_or(i64::MAX), id],
                    )?;
                    self.append_action_tx(
                        &tx,
                        "a2a",
                        team_name,
                        &id,
                        serde_json::json!({"action": "lease_a2a", "lease_until_ms": until}),
                        now_ms,
                    )?;
                    out.push(Self::load_a2a_by_id_tx(&tx, &id)?);
                    continue;
                }
            }
            out.push(rec);
        }
        tx.commit()?;
        Ok(out)
    }

    /// Explicitly acknowledge an A2A message; enforced by Verus `evaluate_reply_settlement` so
    /// non-recipients cannot ack (`N1`) and `Dispatch` envelopes require a `Result` reply (`I12`)!
    pub fn ack_a2a(
        &self,
        msg_id: &str,
        actor_team: &str,
        now_ms: u64,
    ) -> Result<A2aMessageRecord, TeamLoomError> {
        validate_identifier("msg_id", msg_id)?;
        validate_identifier("actor_team", actor_team)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let msg = Self::load_a2a_by_id_tx(&tx, msg_id)?;
        let actor_snap = Self::load_seat_snapshot_tx(&tx, actor_team)?;
        let target = Self::resolve_envelope_target_tx(&tx, &msg)?;
        let parent_kind = parse_a2a_kind(&msg.kind)?;
        let is_active_holder =
            Self::is_active_role_holder_tx(&tx, actor_snap.team_id, actor_snap.role, now_ms)?;
        let (settles, _) = evaluate_reply_settlement(
            target,
            parent_kind,
            actor_snap.team_id,
            actor_snap.role,
            is_active_holder,
            A2aMessageKind::Ack,
        );
        if !settles {
            if parent_kind == A2aMessageKind::Dispatch {
                return Err(TeamLoomError::Conflict(
                    "a 'dispatch' envelope can only be settled by a 'result' or 'decision' reply, never pure ack"
                        .to_string(),
                ));
            }
            return Err(TeamLoomError::Forbidden(format!(
                "seat '{actor_team}' is not the authorized addressee of message '{msg_id}'"
            )));
        }

        // Only the first settlement changes the message, after checking the caller as usual.
        let changed = tx.execute(
            "UPDATE a2a_messages
             SET status = 'acked', durably_settled = 1, acked_ms = ?1
             WHERE msg_id = ?2 AND durably_settled = 0",
            params![i64::try_from(now_ms).unwrap_or(i64::MAX), msg_id],
        )?;
        if changed != 0 {
            self.append_action_tx(
                &tx,
                "a2a",
                actor_team,
                msg_id,
                serde_json::json!({"action": "ack_a2a"}),
                now_ms,
            )?;
        }
        let updated = Self::load_a2a_by_id_tx(&tx, msg_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// Record whether a terminal wake injection succeeded; failed wakes stay `wake_pending = true` (`C13`).
    pub fn record_wake_attempt(&self, msg_id: &str, delivered: bool) -> Result<(), TeamLoomError> {
        if !delivered {
            return Ok(());
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        tx.execute(
            "UPDATE a2a_messages SET wake_pending = 0, status = CASE WHEN status = 'queued' THEN 'delivered' ELSE status END
             WHERE msg_id = ?1",
            params![msg_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // PR Gate-Loop Circuit Breaker (`LAW-01`, `LAW-02`, `LAW-04`, `C1..C8`, `T1..T6`, `T11`, `T12`)
    // -------------------------------------------------------------------------

    /// Register a new PR circuit backed by Verus `init_circuit` (`C3`, `C8`).
    #[allow(clippy::too_many_arguments)]
    pub fn register_pr_circuit(
        &self,
        pr_number: u32,
        caller_team: Option<&str>,
        caller_is_operator: bool,
        owner_team: &str,
        head_sha: &str,
        base_sha: &str,
        diff_bytes: &[u8],
        initial_objections: u32,
        default_max_objections: u32,
        requested_max_objections: Option<u32>,
        max_judge_grants: u32,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.register_pr_with_reviewers(
            pr_number,
            caller_team,
            caller_is_operator,
            owner_team,
            head_sha,
            base_sha,
            diff_bytes,
            initial_objections,
            default_max_objections,
            requested_max_objections,
            max_judge_grants,
            now_ms,
            None,
        )
    }

    /// Register a proposed change, optionally pinning both independent reviewers before first sync.
    #[allow(clippy::too_many_arguments)]
    pub fn register_pr_with_reviewers(
        &self,
        pr_number: u32,
        caller_team: Option<&str>,
        caller_is_operator: bool,
        owner_team: &str,
        head_sha: &str,
        base_sha: &str,
        diff_bytes: &[u8],
        initial_objections: u32,
        default_max_objections: u32,
        requested_max_objections: Option<u32>,
        max_judge_grants: u32,
        now_ms: u64,
        reviewers: Option<(&str, &str)>,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        if pr_number == 0 {
            return Err(TeamLoomError::InvalidInput(
                "pr_number must be >= 1".to_string(),
            ));
        }
        validate_git_oid("head_sha", head_sha)?;
        validate_git_oid("base_sha", base_sha)?;
        let (patch_hash, patch_id) = crate::repository::patch_identity(
            self.git_dir.as_deref(),
            base_sha,
            head_sha,
            diff_bytes,
        )?;
        let head_id = nonzero_digest_u64(head_sha.as_bytes());
        let base_id = nonzero_digest_u64(base_sha.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let exists: Option<u32> = tx
            .query_row(
                "SELECT pr_number FROM pr_circuits WHERE pr_number = ?1",
                params![pr_number],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(TeamLoomError::Conflict(format!(
                "PR #{pr_number} circuit already exists; use sync-head or review commands"
            )));
        }

        let owner_snap = Self::load_seat_snapshot_tx(&tx, owner_team)?;
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);
        let (caller_num, caller_role) =
            Self::resolve_actor_tx(&tx, caller_team, caller_is_operator)?;

        if !repository::can_register(
            caller_role,
            caller_num,
            active_header,
            owner_snap.team_id,
            owner_snap.role,
        ) {
            return Err(TeamLoomError::Forbidden(
                "only the active header or operator can register a change for a distinct builder"
                    .into(),
            ));
        }
        let assigned = if let Some((ver, del)) = reviewers {
            let v = Self::load_seat_snapshot_tx(&tx, ver)?;
            let d = Self::load_seat_snapshot_tx(&tx, del)?;
            if !repository::roles_current(v.role, d.role) {
                return Err(TeamLoomError::Forbidden(
                    "expected distinct verifier and delivery reviewer seats".into(),
                ));
            }
            Some((v.team_id, d.team_id))
        } else {
            None
        };

        let outcome = init_circuit(InitialCircuitInput {
            caller_team: caller_num,
            caller_role,
            active_pm_header: active_header,
            owner_team: owner_snap.team_id,
            head_id,
            base_id,
            patch_id,
            initial_objections,
            default_max_objections,
            requested_max_objections,
            max_judge_grants,
            ci_state: CiState::Pending,
            verifier_team: None,
            verifier_verdict: GateVerdict::Pending,
            delivery_team: None,
            delivery_verdict: GateVerdict::Pending,
        })
        .map_err(TeamLoomError::CircuitViolation)?;

        Self::save_circuit_tx(
            &tx,
            pr_number,
            owner_team,
            head_sha,
            base_sha,
            &patch_hash,
            None,
            None,
            None,
            None,
            outcome.state,
            now_ms,
        )?;
        if let Some((ver, del)) = assigned {
            tx.execute(
                "INSERT INTO pr_review_assignments VALUES (?1, ?2, ?3)",
                params![pr_number, ver, del],
            )?;
        }
        Self::append_audit_tx(
            &tx,
            "circuit",
            if caller_is_operator {
                "operator"
            } else {
                caller_team.unwrap_or_default()
            },
            &pr_number.to_string(),
            serde_json::json!({
                "action": "register_pr_circuit",
                "owner": owner_team,
                "reviewers": reviewers,
                "repository_synced": false,
                "repository_derived": self.git_dir.is_some(),
                "head_sha": head_sha,
                "patch_hash": patch_hash,
                "status": format_circuit_status(outcome.state.status),
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        if outcome.tripped_now {
            return Err(TeamLoomError::TrippedGateLoop {
                pr_number,
                objection_count: outcome.state.objection_count,
                max_objections: outcome.state.max_objections,
            });
        }
        Ok(rec)
    }

    fn repository_observed(conn: &Connection, pr_number: u32) -> Result<bool, TeamLoomError> {
        let matched = conn.query_row(
            "SELECT c.head_sha = r.head_sha, c.base_sha = r.base_sha, c.patch_hash = r.patch_hash
             FROM pr_circuits c JOIN pr_repository_heads r USING (pr_number)
             WHERE pr_number = ?1",
            params![pr_number], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).optional()?;
        Ok(matched.is_some_and(|(h, b, p)| repository::evidence_current(h, b, p)))
    }

    fn check_pr_evidence_tx(conn: &Connection, pr_number: u32) -> Result<(), TeamLoomError> {
        if !Self::repository_observed(conn, pr_number)? {
            return Err(TeamLoomError::Conflict(
                "awaiting explicit repository sync-head".into(),
            ));
        }
        Ok(())
    }

    fn check_review_roles_tx(
        conn: &Connection,
        record: &PrCircuitRecord,
    ) -> Result<(), TeamLoomError> {
        let (Some(ver), Some(del)) = (&record.verifier_team, &record.delivery_team) else {
            return Err(TeamLoomError::Forbidden(
                "both review roles are required".into(),
            ));
        };
        let v = Self::load_seat_snapshot_tx(conn, ver)?;
        let d = Self::load_seat_snapshot_tx(conn, del)?;
        if !repository::roles_current(v.role, d.role) {
            return Err(TeamLoomError::Forbidden(
                "review roles changed after approval".into(),
            ));
        }
        Ok(())
    }

    // One target per control plane. Commit order resolves even same-timestamp observations.
    fn target_tip_tx(conn: &Connection) -> Result<Option<String>, TeamLoomError> {
        Ok(conn
            .query_row(
                "SELECT CASE json_extract(detail_json,'$.action')
                 WHEN 'observe_pr_merge' THEN json_extract(detail_json,'$.merge_commit_sha')
                 ELSE json_extract(detail_json,'$.target_tip_sha') END
             FROM audit_events WHERE category='circuit'
               AND json_extract(detail_json,'$.action') IN ('observe_pr_merge','observe_target')
             ORDER BY event_seq DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn base_current_tx(conn: &Connection, base: &str) -> Result<bool, TeamLoomError> {
        let tip = Self::target_tip_tx(conn)?;
        Ok(repository::target_matches(
            tip.is_some(),
            tip.as_deref() == Some(base),
        ))
    }

    fn observe_target_tx(
        &self,
        conn: &Connection,
        tip: &str,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        validate_git_oid("target_tip_sha", tip)?;
        if Self::target_tip_tx(conn)?.as_deref() != Some(tip) {
            Self::append_audit_tx(
                conn,
                "circuit",
                self.repository_actor,
                "target",
                serde_json::json!({"action":"observe_target","target_tip_sha":tip}),
                now_ms,
            )?;
        }
        Ok(())
    }

    /// Report the target branch independently of a PR's tested base, even before registration.
    pub fn observe_target(&self, target_tip_sha: &str, now_ms: u64) -> Result<(), TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        self.observe_target_tx(&tx, target_tip_sha, now_ms)?;
        tx.commit()?;
        Ok(())
    }

    /// Synchronize observed PR head, target base, and `git patch-id --verbatim` diff (`C2a`, `C4`, `N8`, `I3`).
    pub fn sync_pr_head(
        &self,
        pr_number: u32,
        new_head_sha: &str,
        new_base_sha: &str,
        diff_bytes: &[u8],
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.sync_pr_head_with_target(
            pr_number,
            new_head_sha,
            new_base_sha,
            diff_bytes,
            now_ms,
            None,
        )
    }

    /// Report the PR and an optional independently observed target in one atomic write.
    /// A PR base alone never moves the authoritative branch.
    pub fn sync_pr_head_with_target(
        &self,
        pr_number: u32,
        new_head_sha: &str,
        new_base_sha: &str,
        diff_bytes: &[u8],
        now_ms: u64,
        target_tip_sha: Option<&str>,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        validate_git_oid("new_head_sha", new_head_sha)?;
        validate_git_oid("new_base_sha", new_base_sha)?;
        // Hosts report the current target ref. A stale PR may contain only its merge base.
        let contained;
        let new_base_sha = if let Some(repo) = &self.git_dir {
            if target_tip_sha == Some(new_base_sha) {
                contained = crate::repository::merge_base(repo, new_base_sha, new_head_sha)?;
                contained.as_str()
            } else {
                new_base_sha
            }
        } else {
            new_base_sha
        };
        let (new_patch_hash, new_patch_id) = crate::repository::patch_identity(
            self.git_dir.as_deref(),
            new_base_sha,
            new_head_sha,
            diff_bytes,
        )?;
        let new_head_id = nonzero_digest_u64(new_head_sha.as_bytes());
        let new_base_id = nonzero_digest_u64(new_base_sha.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;

        if let Some(tip) = target_tip_sha {
            self.observe_target_tx(&tx, tip, now_ms)?;
        }
        // Historical databases have no attested head. Never reuse their unsigned approvals.
        let attested = Self::repository_observed(&tx, pr_number)?;
        let prior = if attested {
            loaded.formal
        } else {
            repository::first_sync(loaded.formal)
        };
        let mut outcome = step_sync_head(prior, new_head_id, new_base_id, new_patch_id)
            .map_err(TeamLoomError::CircuitViolation)?;

        let (ver_name, del_name) = if attested && new_patch_hash != loaded.record.patch_hash {
            let (ver, ver_name) = review::latest(&tx, pr_number, &new_patch_hash, false)?;
            let (del, del_name) = review::latest(&tx, pr_number, &new_patch_hash, true)?;
            outcome.state = teamloom_formal::review::restore_patch_reviews(outcome.state, ver, del)
                .map_err(TeamLoomError::CircuitViolation)?;
            (ver_name, del_name)
        } else {
            (
                loaded
                    .record
                    .verifier_team
                    .filter(|_| outcome.state.verifier_team.is_some()),
                loaded
                    .record
                    .delivery_team
                    .filter(|_| outcome.state.delivery_team.is_some()),
            )
        };

        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            new_head_sha,
            new_base_sha,
            &new_patch_hash,
            ver_name.as_deref(),
            del_name.as_deref(),
            loaded
                .record
                .residual_accepted_patch_hash
                .as_deref()
                .filter(|_| attested),
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        tx.execute(
            "INSERT INTO pr_repository_heads (pr_number, head_sha, base_sha, patch_hash, source)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(pr_number) DO UPDATE SET head_sha=excluded.head_sha, base_sha=excluded.base_sha,
                 patch_hash=excluded.patch_hash, source=excluded.source",
            params![pr_number,new_head_sha,new_base_sha,new_patch_hash,self.repository_actor],
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            self.repository_actor,
            &pr_number.to_string(),
            serde_json::json!({
                "action": "sync_pr_head",
                "repository_derived": self.git_dir.is_some(),
                "new_head_sha": new_head_sha,
                "new_base_sha": new_base_sha,
                "new_patch_hash": new_patch_hash,
                "patch_preserved": attested.then_some(new_patch_hash == loaded.record.patch_hash),
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Record CI rollup bound strictly to `target_head_sha == current.head_sha` (`C4`, `N2`).
    pub fn record_pr_ci(
        &self,
        pr_number: u32,
        target_head_sha: &str,
        ci_state_str: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.record_pr_ci_with_check(pr_number, target_head_sha, ci_state_str, now_ms)
            .map(|(record, _)| record)
    }

    /// Return a repository check from the same transaction, without issuing a merge permit.
    pub fn record_pr_ci_with_check(
        &self,
        pr_number: u32,
        target_head_sha: &str,
        ci_state_str: &str,
        now_ms: u64,
    ) -> Result<(PrCircuitRecord, &'static str), TeamLoomError> {
        validate_git_oid("target_head_sha", target_head_sha)?;
        let ci = parse_ci_state(ci_state_str)?;
        let target_head_id = nonzero_digest_u64(target_head_sha.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        Self::check_pr_evidence_tx(&tx, pr_number)?;
        if target_head_sha != loaded.record.head_sha {
            return Err(TeamLoomError::CircuitViolation(
                teamloom_formal::circuit::CircuitError::StaleCommitTarget,
            ));
        }

        let outcome = step_record_ci(loaded.formal, target_head_id, ci)
            .map_err(TeamLoomError::CircuitViolation)?;

        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            &loaded.record.head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            loaded.record.verifier_team.as_deref(),
            loaded.record.delivery_team.as_deref(),
            loaded.record.residual_accepted_patch_hash.as_deref(),
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            self.repository_actor,
            &pr_number.to_string(),
            serde_json::json!({
                "action": "record_pr_ci",
                "target_head_sha": target_head_sha,
                "patch_hash": loaded.record.patch_hash,
                "ci_state": format_ci_state(ci),
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        let check = if repository::publication_fails(
            outcome.state.status == CircuitStatus::TrippedGateLoop,
            outcome.state.verifier_verdict == GateVerdict::Hold,
            rec.residual_accepted_patch_hash.as_ref() == Some(&rec.patch_hash),
            outcome.state.delivery_verdict == GateVerdict::Hold,
        ) {
            "failure"
        } else if let Some(header) = Self::active_role_holder_tx(&tx, "pm-header", now_ms)? {
            if teamloom_formal::circuit::check_request_merge_permit(
                outcome.state,
                header,
                ActorRole::PmHeader,
                header,
            )
            .is_ok()
                && Self::check_review_roles_tx(&tx, &rec).is_ok()
                && Self::base_current_tx(&tx, &rec.base_sha)?
            {
                "success"
            } else {
                "pending"
            }
        } else {
            "pending"
        };
        tx.commit()?;
        Ok((rec, check))
    }

    /// Record an independent verifier or delivery review verdict bound to `target_patch_hash`
    /// (`C1`, `C2a`, `C4`, `C8`, `N2`).
    ///
    /// **Commit-before-error (`C1`, `T1`)**: When a `Hold` exceeds `max_objections`, SQLite commits
    /// `TrippedGateLoop` and the audit event **before** returning `Err(TeamLoomError::TrippedGateLoop)`.
    pub fn record_pr_review(
        &self,
        pr_number: u32,
        is_delivery_gate: bool,
        reviewer_team: &str,
        target_patch_hash: &str,
        verdict_str: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.record_pr_review_with_report(
            pr_number,
            is_delivery_gate,
            reviewer_team,
            target_patch_hash,
            verdict_str,
            None,
            now_ms,
        )
    }

    /// Bind a full report digest to this exact review. Replays return current state with no writes.
    #[allow(clippy::too_many_arguments)]
    pub fn record_pr_review_with_report(
        &self,
        pr_number: u32,
        is_delivery_gate: bool,
        reviewer_team: &str,
        target_patch_hash: &str,
        verdict_str: &str,
        report: Option<&str>,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        self.record_session_review(
            pr_number,
            is_delivery_gate,
            reviewer_team,
            target_patch_hash,
            verdict_str,
            report,
            None,
            now_ms,
        )
    }

    /// Require reviewers to supply their registered native session for every new verdict.
    #[must_use]
    pub fn require_review_session(mut self, required: bool) -> Self {
        self.require_review_session = required;
        self
    }

    /// Check the reported session against the seat inside the review transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn record_session_review(
        &self,
        pr_number: u32,
        is_delivery_gate: bool,
        reviewer_team: &str,
        target_patch_hash: &str,
        verdict_str: &str,
        report: Option<&str>,
        session_id: Option<&str>,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        validate_identifier("reviewer_team", reviewer_team)?;
        validate_git_oid("target_patch_hash", target_patch_hash)?;
        let verdict = parse_gate_verdict(verdict_str)?;
        if report.is_some_and(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(TeamLoomError::InvalidInput(
                "expected a SHA-256 report digest".into(),
            ));
        }
        let report = report.map(str::to_ascii_lowercase);
        let target_patch_id = nonzero_digest_u64(target_patch_hash.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        Self::check_pr_evidence_tx(&tx, pr_number)?;
        if target_patch_hash != loaded.record.patch_hash {
            return Err(TeamLoomError::CircuitViolation(
                teamloom_formal::circuit::CircuitError::StalePatchTarget,
            ));
        }

        let registered: Option<String> = tx
            .query_row(
                "SELECT session_id FROM teams WHERE team_name=?1",
                [reviewer_team],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if !repository::session_matches(
            self.require_review_session,
            session_id.is_some(),
            registered.as_deref() == session_id,
        ) {
            return Err(TeamLoomError::Forbidden(
                "review session missing or replaced".into(),
            ));
        }
        let reviewer_snap = Self::load_seat_snapshot_tx(&tx, reviewer_team)?;
        let assigned = tx.query_row("SELECT verifier_team_num,delivery_team_num FROM pr_review_assignments WHERE pr_number=?1",
            params![pr_number], |r| if is_delivery_gate {r.get(1)} else {r.get(0)}).optional()?;
        let previous = if is_delivery_gate {
            loaded.formal.delivery_team
        } else {
            loaded.formal.verifier_team
        };
        if !repository::may_review(
            reviewer_snap.role,
            is_delivery_gate,
            previous == Some(reviewer_snap.team_id),
            verdict,
            assigned,
            reviewer_snap.team_id,
        ) {
            return Err(TeamLoomError::Forbidden(
                "the assigned review seat must sign its own gate".into(),
            ));
        }
        if !review::record(
            &tx,
            pr_number,
            target_patch_hash,
            is_delivery_gate,
            reviewer_team,
            verdict,
            report.as_deref(),
            loaded.formal,
            reviewer_snap.team_id,
        )? {
            return Ok(loaded.record);
        }
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);
        let was_tripped = loaded.formal.status == CircuitStatus::TrippedGateLoop;

        let outcome = step_record_review(
            loaded.formal,
            active_header,
            is_delivery_gate,
            reviewer_snap.team_id,
            target_patch_id,
            verdict,
        )
        .map_err(TeamLoomError::CircuitViolation)?;

        let ver_name = if !is_delivery_gate {
            if verdict == GateVerdict::Pending {
                None
            } else {
                Some(reviewer_team)
            }
        } else {
            loaded.record.verifier_team.as_deref()
        };
        let del_name = if is_delivery_gate {
            if verdict == GateVerdict::Pending {
                None
            } else {
                Some(reviewer_team)
            }
        } else {
            loaded.record.delivery_team.as_deref()
        };

        let res_hash = if outcome.state.residual_accepted_patch_id.is_some() {
            loaded.record.residual_accepted_patch_hash.as_deref()
        } else {
            None
        };

        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            &loaded.record.head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            ver_name,
            del_name,
            res_hash,
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            reviewer_team,
            &pr_number.to_string(),
            serde_json::json!({
                "action": "record_pr_review",
                "session_id": session_id,
                "report": report,
                "target_patch_hash": target_patch_hash,
                "head_sha": loaded.record.head_sha,
                "patch_hash": loaded.record.patch_hash,
                "authenticated_role": format_actor_role(reviewer_snap.role),
                "gate": if is_delivery_gate { "delivery" } else { "verifier" },
                "verdict": format_gate_verdict(verdict),
                "objection_count": outcome.state.objection_count,
                "tripped_now": outcome.tripped_now,
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;

        if outcome.tripped_now && !was_tripped {
            return Err(TeamLoomError::TrippedGateLoop {
                pr_number,
                objection_count: outcome.state.objection_count,
                max_objections: outcome.state.max_objections,
            });
        }
        Ok(rec)
    }

    /// Bounded Judge single-round override (`C2b`, `C2c`, `C5`, `T6`).
    pub fn judge_grant_next_round(
        &self,
        pr_number: u32,
        caller_team: Option<&str>,
        caller_is_operator: bool,
        rationale_en: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        let has_rationale = !rationale_en.trim().is_empty();
        if has_rationale {
            validate_english_a2a_text("rationale_en", rationale_en, true)?;
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);
        let (caller_num, caller_role) =
            Self::resolve_actor_tx(&tx, caller_team, caller_is_operator)?;

        let outcome = step_judge_grant_round(
            loaded.formal,
            caller_num,
            caller_role,
            active_header,
            has_rationale,
        )
        .map_err(TeamLoomError::CircuitViolation)?;

        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            &loaded.record.head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            loaded.record.verifier_team.as_deref(),
            loaded.record.delivery_team.as_deref(),
            loaded.record.residual_accepted_patch_hash.as_deref(),
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            if caller_is_operator {
                "operator"
            } else {
                caller_team.unwrap_or_default()
            },
            &pr_number.to_string(),
            serde_json::json!({
                "action": "judge_grant_next_round",
                "granted_objection": outcome.state.override_objection_granted,
                "rationale": rationale_en,
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Bounded Judge `accept_residuals` (`T6`, `T12`): waives a verifier `Hold` for `target_patch_hash`
    /// ONLY (never waiving CI or delivery review!).
    pub fn judge_accept_residuals(
        &self,
        pr_number: u32,
        caller_team: Option<&str>,
        caller_is_operator: bool,
        target_patch_hash: &str,
        rationale_en: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        validate_git_oid("target_patch_hash", target_patch_hash)?;
        let has_rationale = !rationale_en.trim().is_empty();
        if has_rationale {
            validate_english_a2a_text("rationale_en", rationale_en, true)?;
        }
        let target_patch_id = nonzero_digest_u64(target_patch_hash.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        if target_patch_hash != loaded.record.patch_hash {
            return Err(TeamLoomError::CircuitViolation(
                teamloom_formal::circuit::CircuitError::StalePatchTarget,
            ));
        }
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);
        let (caller_num, caller_role) =
            Self::resolve_actor_tx(&tx, caller_team, caller_is_operator)?;

        let outcome = step_judge_accept_residuals(
            loaded.formal,
            caller_num,
            caller_role,
            active_header,
            target_patch_id,
            has_rationale,
        )
        .map_err(TeamLoomError::CircuitViolation)?;

        if loaded.formal == outcome.state {
            return Ok(loaded.record);
        }
        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            &loaded.record.head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            loaded.record.verifier_team.as_deref(),
            loaded.record.delivery_team.as_deref(),
            Some(target_patch_hash),
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            if caller_is_operator {
                "operator"
            } else {
                caller_team.unwrap_or_default()
            },
            &pr_number.to_string(),
            serde_json::json!({
                "action": "judge_accept_residuals",
                "target_patch_hash": target_patch_hash,
                "rationale": rationale_en,
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Always record an observed repository merge commit (`C6a`, `T11`), tagging `conforming` vs `out_of_band`.
    pub fn observe_pr_merge(
        &self,
        pr_number: u32,
        merged_head_sha: &str,
        merge_commit_sha: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        validate_git_oid("merged_head_sha", merged_head_sha)?;
        validate_git_oid("merge_commit_sha", merge_commit_sha)?;
        let merged_head_id = nonzero_digest_u64(merged_head_sha.as_bytes());
        let merge_commit_id = nonzero_digest_u64(merge_commit_sha.as_bytes());

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);

        // Ensure equality check in Verus matches exact 40-hex string comparison too.
        let effective_merged_id = if merged_head_sha == loaded.record.head_sha {
            loaded.formal.head_id
        } else if merged_head_id == loaded.formal.head_id {
            merged_head_id ^ 1
        } else {
            merged_head_id
        };

        let mut outcome = step_observe_merge(
            loaded.formal,
            effective_merged_id,
            merge_commit_id,
            active_header,
        )
        .map_err(TeamLoomError::CircuitViolation)?;

        outcome.state.merge_conformity = Some(permit::settle(
            &tx,
            &loaded.record,
            merged_head_sha,
            outcome.state.merge_conformity == Some(MergeConformity::Conforming)
                && Self::check_pr_evidence_tx(&tx, pr_number).is_ok()
                && Self::check_review_roles_tx(&tx, &loaded.record).is_ok(),
        )?);
        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            merged_head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            loaded.record.verifier_team.as_deref(),
            loaded.record.delivery_team.as_deref(),
            loaded.record.residual_accepted_patch_hash.as_deref(),
            Some(merge_commit_sha),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            self.repository_actor,
            &pr_number.to_string(),
            serde_json::json!({
                "action": "observe_pr_merge",
                "merged_head_sha": merged_head_sha,
                "merge_commit_sha": merge_commit_sha,
                "conformity": outcome.state.merge_conformity.map(format_merge_conformity),
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Explicitly abandon an unmerged PR circuit (`T12`).
    pub fn abandon_pr_circuit(
        &self,
        pr_number: u32,
        caller_team: Option<&str>,
        caller_is_operator: bool,
        rationale_en: &str,
        now_ms: u64,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        let has_rationale = !rationale_en.trim().is_empty();
        if has_rationale {
            validate_english_a2a_text("rationale_en", rationale_en, true)?;
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        permit::check_abandon(&tx, pr_number)?;
        let loaded = Self::load_circuit_full_tx(&tx, pr_number)?;
        let active_header = Self::active_role_holder_tx(&tx, "pm-header", now_ms)?.unwrap_or(0);
        let (caller_num, caller_role) =
            Self::resolve_actor_tx(&tx, caller_team, caller_is_operator)?;

        let outcome = step_abandon_circuit(
            loaded.formal,
            caller_num,
            caller_role,
            active_header,
            has_rationale,
        )
        .map_err(TeamLoomError::CircuitViolation)?;

        Self::save_circuit_tx(
            &tx,
            pr_number,
            &loaded.record.owner_team,
            &loaded.record.head_sha,
            &loaded.record.base_sha,
            &loaded.record.patch_hash,
            loaded.record.verifier_team.as_deref(),
            loaded.record.delivery_team.as_deref(),
            loaded.record.residual_accepted_patch_hash.as_deref(),
            loaded.record.merge_commit_sha.as_deref(),
            outcome.state,
            now_ms,
        )?;
        Self::append_audit_tx(
            &tx,
            "circuit",
            if caller_is_operator {
                "operator"
            } else {
                caller_team.unwrap_or_default()
            },
            &pr_number.to_string(),
            serde_json::json!({
                "action": "abandon_pr_circuit",
                "rationale": rationale_en,
            }),
            now_ms,
        )?;
        let rec = Self::load_circuit_record_tx(&tx, pr_number)?;
        tx.commit()?;
        Ok(rec)
    }

    /// List all tracked PR circuits.
    pub fn list_pr_circuits(&self) -> Result<Vec<PrCircuitRecord>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT pr_number FROM pr_circuits ORDER BY pr_number ASC")?;
        let nums: Vec<u32> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut out = Vec::new();
        for n in nums {
            out.push(Self::load_circuit_record_tx(&conn, n)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Constitutional Laws (`C7`) & Teamwork Runs (`N10`)
    // -------------------------------------------------------------------------

    /// Bilaterally ratify or upgrade a constitutional law (`C7a`, `C7b`, `T8`).
    #[allow(clippy::too_many_arguments)]
    pub fn ratify_law(
        &self,
        law_id: &str,
        new_version: u32,
        title: &str,
        body_en: &str,
        header_team: &str,
        pair_team: &str,
        now_ms: u64,
    ) -> Result<LawRecord, TeamLoomError> {
        validate_identifier("law_id", law_id)?;
        validate_english_a2a_text("title", title, false)?;
        validate_english_a2a_text("body_en", body_en, true)?;

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let h_snap = Self::load_seat_snapshot_tx(&tx, header_team)?;
        let p_snap = Self::load_seat_snapshot_tx(&tx, pair_team)?;
        let h_ok = h_snap.role == ActorRole::PmHeader
            && Self::is_active_role_holder_tx(&tx, h_snap.team_id, ActorRole::PmHeader, now_ms)?;
        let p_ok = p_snap.role == ActorRole::PmPair
            && Self::is_active_role_holder_tx(&tx, p_snap.team_id, ActorRole::PmPair, now_ms)?;

        let prior_ver: Option<u32> = tx
            .query_row(
                "SELECT version FROM harness_laws WHERE law_id = ?1",
                params![law_id],
                |r| r.get(0),
            )
            .optional()?;

        let ver = validate_law_ratification(
            h_ok,
            p_ok,
            h_snap.team_id,
            p_snap.team_id,
            prior_ver,
            new_version,
        )
        .map_err(TeamLoomError::GovernanceViolation)?;

        tx.execute(
            "INSERT INTO harness_laws (law_id, version, title, body_en, header_ratifier, pair_ratifier, ratified_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(law_id) DO UPDATE SET
                 version = excluded.version,
                 title = excluded.title,
                 body_en = excluded.body_en,
                 header_ratifier = excluded.header_ratifier,
                 pair_ratifier = excluded.pair_ratifier,
                 ratified_ms = excluded.ratified_ms",
            params![
                law_id,
                ver,
                title,
                body_en,
                header_team,
                pair_team,
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        Self::append_audit_tx(
            &tx,
            "law",
            header_team,
            law_id,
            serde_json::json!({
                "version": ver,
                "header_ratifier": header_team,
                "pair_ratifier": pair_team,
            }),
            now_ms,
        )?;
        tx.commit()?;
        Ok(LawRecord {
            law_id: law_id.to_string(),
            version: ver,
            title: title.to_string(),
            body_en: body_en.to_string(),
            header_ratifier: header_team.to_string(),
            pair_ratifier: pair_team.to_string(),
            ratified_ms: now_ms,
        })
    }

    /// Record one PM seat's consent toward bilateral law ratification (`T6`, `C7`);
    /// commits to `harness_laws` only once BOTH active `pm-header` and `pm-pair` submit matching law text.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_law_consent(
        &self,
        caller_team: &str,
        law_id: &str,
        new_version: u32,
        title: &str,
        body_en: &str,
        header_team: &str,
        pair_team: &str,
        now_ms: u64,
    ) -> Result<(bool, Option<LawRecord>), TeamLoomError> {
        validate_identifier("law_id", law_id)?;
        validate_english_a2a_text("title", title, false)?;
        validate_english_a2a_text("body_en", body_en, true)?;
        if new_version > 10_000 {
            return Err(TeamLoomError::InvalidInput(
                "law version out of range".to_string(),
            ));
        }
        let seat_role = if caller_team == header_team {
            "pm-header"
        } else if caller_team == pair_team {
            "pm-pair"
        } else {
            return Err(TeamLoomError::Forbidden(
                "only the active pm-header or pm-pair seat may submit law consent".to_string(),
            ));
        };
        let payload_sha = sha256_hex(
            format!("{law_id}\n{new_version}\n{header_team}\n{pair_team}\n{title}\n{body_en}")
                .as_bytes(),
        );
        {
            let lock = self.lock_conn()?;
            let conn = self.transaction(&lock)?;
            let snap = Self::load_seat_snapshot_tx(&conn, caller_team)?;
            let expected_role = parse_actor_role(seat_role)?;
            if snap.role != expected_role
                || !Self::is_active_role_holder_tx(&conn, snap.team_id, expected_role, now_ms)?
            {
                return Err(TeamLoomError::Forbidden(format!(
                    "seat '{caller_team}' is not the active '{seat_role}'"
                )));
            }
            let signed = conn.execute(
                "INSERT INTO pending_law_consents (law_id, version, payload_sha256, seat_role, seat_team, consented_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(law_id, version, seat_role) DO UPDATE SET
                    payload_sha256 = excluded.payload_sha256,
                    seat_team = excluded.seat_team,
                    consented_ms = excluded.consented_ms
                 WHERE seat_team != excluded.seat_team OR payload_sha256 != excluded.payload_sha256",
                params![
                    law_id,
                    new_version,
                    payload_sha,
                    seat_role,
                    caller_team,
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                ],
            )?;
            if signed != 0 {
                self.append_action_tx(
                    &conn,
                    "law",
                    caller_team,
                    law_id,
                    serde_json::json!({
                        "action": "submit_law_consent", "version": new_version,
                        "role": seat_role, "payload_sha256": payload_sha,
                    }),
                    now_ms,
                )?;
            }
            let peer_role = if seat_role == "pm-header" {
                "pm-pair"
            } else {
                "pm-header"
            };
            let peer_sha: Option<String> = conn
                .query_row(
                    "SELECT payload_sha256 FROM pending_law_consents
                     WHERE law_id = ?1 AND version = ?2 AND seat_role = ?3",
                    params![law_id, new_version, peer_role],
                    |r| r.get(0),
                )
                .optional()?;
            conn.commit()?;
            if peer_sha.as_deref() != Some(payload_sha.as_str()) {
                return Ok((false, None));
            }
        }
        let ratified = self.ratify_law(
            law_id,
            new_version,
            title,
            body_en,
            header_team,
            pair_team,
            now_ms,
        )?;
        Ok((true, Some(ratified)))
    }

    /// List all bilaterally ratified constitutional laws (`C7`).
    pub fn list_laws(&self) -> Result<Vec<LawRecord>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT law_id, version, title, body_en, header_ratifier, pair_ratifier, ratified_ms
             FROM harness_laws ORDER BY law_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let ms_i: i64 = r.get(6)?;
            Ok(LawRecord {
                law_id: r.get(0)?,
                version: r.get(1)?,
                title: r.get(2)?,
                body_en: r.get(3)?,
                header_ratifier: r.get(4)?,
                pair_ratifier: r.get(5)?,
                ratified_ms: u64::try_from(ms_i).unwrap_or(0),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Upsert a `teamwork_runs` orchestration state while enforcing terminal absorbing states (`N10`).
    pub fn upsert_teamwork_run(
        &self,
        run_id: &str,
        scope: &str,
        mode: &str,
        next_state_str: &str,
        spec_json: &serde_json::Value,
        now_ms: u64,
    ) -> Result<String, TeamLoomError> {
        validate_identifier("run_id", run_id)?;
        validate_identifier("scope", scope)?;
        let next_state = parse_teamwork_run_state(next_state_str)?;

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        Self::require_scope_writable_tx(&tx, scope)?;
        let prior_raw: Option<(String, String)> = tx
            .query_row(
                "SELECT scope, state FROM teamwork_runs WHERE run_id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let prior_state = match prior_raw {
            Some((prior_scope, state)) => {
                check_project_write(false, prior_scope != scope)
                    .map_err(TeamLoomError::KanbanViolation)?;
                Some(parse_teamwork_run_state(&state)?)
            }
            None => None,
        };
        let committed = validate_teamwork_run_transition(prior_state, next_state)
            .map_err(TeamLoomError::GovernanceViolation)?;
        let state_label = format_teamwork_run_state(committed);

        tx.execute(
            "INSERT INTO teamwork_runs (run_id, scope, mode, state, spec_json, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(run_id) DO UPDATE SET
                 state = excluded.state,
                 spec_json = excluded.spec_json,
                 updated_ms = excluded.updated_ms",
            params![
                run_id,
                scope,
                mode,
                state_label,
                serde_json::to_string(spec_json).unwrap_or_else(|_| "{}".to_string()),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok(state_label.to_string())
    }

    // -------------------------------------------------------------------------
    // Durable Tasks, Signals, Park/Sleep, & Code-Mode Replay Journal (`T10`, `I1`, `I2`)
    // -------------------------------------------------------------------------

    /// Create or fetch a durable orchestrated task.
    pub fn create_durable_task(
        &self,
        task_id: &str,
        owner_team: &str,
        restart_limit: u32,
        now_ms: u64,
    ) -> Result<DurableTaskRecord, TeamLoomError> {
        validate_identifier("task_id", task_id)?;
        validate_identifier("owner_team", owner_team)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let created = tx.execute(
            "INSERT OR IGNORE INTO durable_tasks (
                task_id, owner_team, status, restarts, restart_limit,
                wait_policy, wait_signals_json, wait_until_ms, last_wake_kind, updated_ms
             ) VALUES (?1, ?2, 'runnable', 0, ?3, NULL, '[]', NULL, 'still_sleeping', ?4)",
            params![
                task_id,
                owner_team,
                restart_limit.max(1),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        if created != 0 {
            self.append_action_tx(
                &tx,
                "durable",
                owner_team,
                task_id,
                serde_json::json!({"action": "create_durable_task"}),
                now_ms,
            )?;
        }
        Self::sweep_task_deadline_tx(&tx, task_id, now_ms)?;
        let rec = Self::load_durable_task_tx(&tx, task_id)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Load an existing durable task record by `task_id`.
    pub fn get_durable_task(&self, task_id: &str) -> Result<DurableTaskRecord, TeamLoomError> {
        let conn = self.lock_conn()?;
        Self::load_durable_task_tx(&conn, task_id)
    }

    /// Check whether every `(signal_name, signal_key)` for `task_id` has already been consumed (`T10` restart replay).
    pub fn are_signals_consumed(
        &self,
        task_id: &str,
        signals: &[(String, String)],
    ) -> Result<bool, TeamLoomError> {
        if signals.is_empty() {
            return Ok(false);
        }
        let conn = self.lock_conn()?;
        for (sname, skey) in signals {
            let st: Option<String> = conn
                .query_row(
                    "SELECT slot_state FROM durable_signals
                     WHERE task_id = ?1 AND signal_name = ?2 AND signal_key = ?3",
                    params![task_id, sname, skey],
                    |r| r.get(0),
                )
                .optional()?;
            if st.as_deref() != Some("consumed") {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Park a durable task on typed signals and/or deadline (`step_park_task` — `I1`).
    pub fn park_durable_task(
        &self,
        task_id: &str,
        policy: WaitPolicy,
        wait_signals: Vec<(String, String)>,
        until_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<DurableTaskRecord, TeamLoomError> {
        validate_identifier("task_id", task_id)?;
        for (sname, skey) in &wait_signals {
            validate_identifier("signal_name", sname)?;
            validate_identifier("signal_key", skey)?;
        }

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let mut current = Self::load_durable_task_tx(&tx, task_id)?;
        let cur_status = parse_durable_status(&current.status)?;

        let mut available_count: u32 = 0;
        let mut any_consumed_or_expired = false;
        for (sname, skey) in &wait_signals {
            let slot: Option<String> = tx
                .query_row(
                    "SELECT slot_state FROM durable_signals
                     WHERE task_id = ?1 AND signal_name = ?2 AND signal_key = ?3",
                    params![task_id, sname, skey],
                    |r| r.get(0),
                )
                .optional()?;
            match slot.as_deref() {
                Some("available") => available_count = available_count.saturating_add(1),
                Some("consumed" | "expired") => any_consumed_or_expired = true,
                _ => {}
            }
        }

        let total_signals = u32::try_from(wait_signals.len()).unwrap_or(u32::MAX);
        let (next_status, wake_kind, next_restarts) = step_park_task(
            cur_status,
            total_signals,
            available_count,
            any_consumed_or_expired,
            until_ms.is_some(),
            policy,
        )
        .map_err(TeamLoomError::ParkViolation)?;

        if wake_kind == WakeKind::EarlySignal {
            for (sname, skey) in &wait_signals {
                tx.execute(
                    "UPDATE durable_signals SET slot_state = 'consumed', updated_ms = ?1
                     WHERE task_id = ?2 AND signal_name = ?3 AND signal_key = ?4 AND slot_state = 'available'",
                    params![
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                        task_id,
                        sname,
                        skey,
                    ],
                )?;
                if policy == WaitPolicy::Any {
                    break;
                }
            }
        }

        let keep_wait = next_status == DurableStatus::Sleeping;
        let signals_json = if keep_wait {
            serde_json::to_string(&wait_signals).unwrap_or_else(|_| "[]".to_string())
        } else {
            "[]".to_string()
        };
        let pol_str = if keep_wait {
            Some(format_wait_policy(policy))
        } else {
            None
        };
        let eff_until = if keep_wait { until_ms } else { None };

        tx.execute(
            "UPDATE durable_tasks
             SET status = ?1, restarts = ?2, wait_policy = ?3, wait_signals_json = ?4,
                 wait_until_ms = ?5, last_wake_kind = ?6, updated_ms = ?7
             WHERE task_id = ?8",
            params![
                format_durable_status(next_status),
                next_restarts,
                pol_str,
                signals_json,
                eff_until.and_then(|v| i64::try_from(v).ok()),
                format_wake_kind(wake_kind),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
                task_id,
            ],
        )?;
        let rec = Self::load_durable_task_tx(&tx, task_id)?;
        // A repeated wait may refresh updated_ms without changing any condition.
        current.updated_ms = rec.updated_ms;
        if wake_kind == WakeKind::EarlySignal || rec != current {
            self.append_action_tx(
                &tx,
                "durable",
                &current.owner_team,
                task_id,
                serde_json::json!({
                    "action": "park_durable_task", "wake_kind": format_wake_kind(wake_kind),
                }),
                now_ms,
            )?;
        }
        tx.commit()?;
        Ok(rec)
    }

    /// Deliver an external typed signal to `(task_id, signal_name, signal_key)` (`T10`, `I1`, `I2`).
    pub fn deliver_durable_signal(
        &self,
        task_id: &str,
        signal_name: &str,
        signal_key: &str,
        payload: &serde_json::Value,
        now_ms: u64,
    ) -> Result<(SignalDeliveryOutcome, Option<DurableTaskRecord>), TeamLoomError> {
        let signal_valid = validate_identifier("task_id", task_id).is_ok()
            && validate_identifier("signal_name", signal_name).is_ok()
            && validate_identifier("signal_key", signal_key).is_ok();
        let payload_str = serde_json::to_string(payload).unwrap_or_else(|_| "null".to_string());
        if let Some(secret_kind) = detect_secret_pattern(&payload_str) {
            return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                "signal payload contains forbidden credential/secret pattern ({secret_kind})"
            )));
        }
        let payload_bytes = payload_str.as_bytes().to_vec();
        let incoming_hash = nonzero_digest_u64(&payload_bytes);

        if !signal_valid {
            let (out, _, _, _) = step_deliver_signal(SignalDeliveryInput {
                task_exists: false,
                task_status: DurableStatus::Runnable,
                slot_state: SignalSlotState::Absent,
                existing_value_hash: None,
                incoming_value_hash: incoming_hash,
                signal_valid: false,
                waiting_on_this_signal: false,
                until_ms: None,
                now_ms,
                policy: WaitPolicy::Any,
                available_after_insert: 0,
                total_wait_signals: 0,
            });
            return Ok((out, None));
        }

        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let task_opt = Self::load_durable_task_tx(&tx, task_id).ok();
        let Some(task) = task_opt else {
            let (out, _, _, _) = step_deliver_signal(SignalDeliveryInput {
                task_exists: false,
                task_status: DurableStatus::Runnable,
                slot_state: SignalSlotState::Absent,
                existing_value_hash: None,
                incoming_value_hash: incoming_hash,
                signal_valid: true,
                waiting_on_this_signal: false,
                until_ms: None,
                now_ms,
                policy: WaitPolicy::Any,
                available_after_insert: 0,
                total_wait_signals: 0,
            });
            return Ok((out, None));
        };

        let task_status = parse_durable_status(&task.status)?;
        let slot_row: Option<(String, String)> = tx
            .query_row(
                "SELECT slot_state, value_hash_u64 FROM durable_signals
                 WHERE task_id = ?1 AND signal_name = ?2 AND signal_key = ?3",
                params![task_id, signal_name, signal_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let (slot_state, existing_hash) = match slot_row {
            None => (SignalSlotState::Absent, None),
            Some((st, h)) => (parse_slot_state(&st), h.parse::<u64>().ok()),
        };

        let waiting_on_this = task
            .wait_signals
            .iter()
            .any(|(n, k)| n == signal_name && k == signal_key);
        let policy = match task.wait_policy.as_deref() {
            Some("all") => WaitPolicy::All,
            _ => WaitPolicy::Any,
        };
        let total_wait = u32::try_from(task.wait_signals.len()).unwrap_or(0);
        let mut avail_after: u32 =
            u32::from(waiting_on_this && slot_state == SignalSlotState::Absent);
        for (wn, wk) in &task.wait_signals {
            if wn == signal_name && wk == signal_key {
                continue;
            }
            let st: Option<String> = tx
                .query_row(
                    "SELECT slot_state FROM durable_signals
                     WHERE task_id = ?1 AND signal_name = ?2 AND signal_key = ?3",
                    params![task_id, wn, wk],
                    |r| r.get(0),
                )
                .optional()?;
            if matches!(st.as_deref(), Some("available" | "consumed")) {
                avail_after = avail_after.saturating_add(1);
            }
        }

        let (outcome, next_task_status, next_slot_state, wake_kind) =
            step_deliver_signal(SignalDeliveryInput {
                task_exists: true,
                task_status,
                slot_state,
                existing_value_hash: existing_hash,
                incoming_value_hash: incoming_hash,
                signal_valid: true,
                waiting_on_this_signal: waiting_on_this,
                until_ms: task.wait_until_ms,
                now_ms,
                policy,
                available_after_insert: avail_after.min(total_wait.max(1)),
                total_wait_signals: total_wait,
            });

        if outcome == SignalDeliveryOutcome::Delivered || wake_kind == WakeKind::DeadlineExpired {
            tx.execute(
                "INSERT INTO durable_signals (
                    task_id, signal_name, signal_key, slot_state, payload_json, value_hash_u64, updated_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(task_id, signal_name, signal_key) DO UPDATE SET
                    slot_state = excluded.slot_state,
                    updated_ms = excluded.updated_ms",
                params![
                    task_id,
                    signal_name,
                    signal_key,
                    format_slot_state(next_slot_state),
                    serde_json::to_string(payload).unwrap_or_else(|_| "null".to_string()),
                    incoming_hash.to_string(),
                    i64::try_from(now_ms).unwrap_or(i64::MAX),
                ],
            )?;
            if next_task_status == DurableStatus::Runnable && task_status == DurableStatus::Sleeping
            {
                if wake_kind == WakeKind::LiveSignal && policy == WaitPolicy::All {
                    for (wn, wk) in &task.wait_signals {
                        tx.execute(
                            "UPDATE durable_signals SET slot_state = 'consumed', updated_ms = ?1
                             WHERE task_id = ?2 AND signal_name = ?3 AND signal_key = ?4",
                            params![i64::try_from(now_ms).unwrap_or(i64::MAX), task_id, wn, wk,],
                        )?;
                    }
                }
                tx.execute(
                    "UPDATE durable_tasks
                     SET status = 'runnable', wait_policy = NULL, wait_signals_json = '[]',
                         wait_until_ms = NULL, last_wake_kind = ?1, updated_ms = ?2
                     WHERE task_id = ?3",
                    params![
                        format_wake_kind(wake_kind),
                        i64::try_from(now_ms).unwrap_or(i64::MAX),
                        task_id,
                    ],
                )?;
            }
            self.append_action_tx(
                &tx,
                "durable",
                "sdk",
                task_id,
                serde_json::json!({
                    "action": "deliver_durable_signal", "wake_kind": format_wake_kind(wake_kind),
                    "slot_sha256": sha256_hex(format!("{signal_name}\n{signal_key}").as_bytes()),
                }),
                now_ms,
            )?;
        }

        let updated = Self::load_durable_task_tx(&tx, task_id)?;
        tx.commit()?;
        Ok((outcome, Some(updated)))
    }

    /// Record a crash/interruption restart against a durable task's `restart_limit` fault breaker.
    pub fn record_durable_restart(
        &self,
        task_id: &str,
        now_ms: u64,
    ) -> Result<DurableTaskRecord, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let task = Self::load_durable_task_tx(&tx, task_id)?;
        let (next_status, next_restarts) = step_record_restart(task.restarts, task.restart_limit);
        tx.execute(
            "UPDATE durable_tasks SET status = ?1, restarts = ?2, updated_ms = ?3 WHERE task_id = ?4",
            params![
                format_durable_status(next_status),
                next_restarts,
                i64::try_from(now_ms).unwrap_or(i64::MAX),
                task_id,
            ],
        )?;
        let updated = Self::load_durable_task_tx(&tx, task_id)?;
        if task.restarts != updated.restarts || task.status != updated.status {
            self.append_action_tx(
                &tx,
                "durable",
                &task.owner_team,
                task_id,
                serde_json::json!({
                    "action": "record_durable_restart", "restarts": updated.restarts,
                    "status": updated.status,
                }),
                now_ms,
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Deterministic Code-Mode replay journal lookup (`lookup_replay_journal`).
    pub fn lookup_journal_entry(
        &self,
        task_id: &str,
        call_key: &str,
        args_json: &serde_json::Value,
    ) -> Result<(JournalLookup, Option<serde_json::Value>), TeamLoomError> {
        validate_identifier("task_id", task_id)?;
        validate_identifier("call_key", call_key)?;
        let args_bytes = serde_json::to_vec(args_json).unwrap_or_default();
        let args_hash = nonzero_digest_u64(&args_bytes);

        let conn = self.lock_conn()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT args_hash_u64, result_json FROM durable_journal
                 WHERE task_id = ?1 AND call_key = ?2",
                params![task_id, call_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let committed_hash = row.as_ref().and_then(|(h, _)| h.parse::<u64>().ok());
        let decision = lookup_replay_journal(committed_hash, args_hash);
        match decision {
            JournalLookup::Miss => Ok((JournalLookup::Miss, None)),
            JournalLookup::HitCached => {
                let parsed = row
                    .and_then(|(_, j)| serde_json::from_str(&j).ok())
                    .unwrap_or(serde_json::Value::Null);
                Ok((JournalLookup::HitCached, Some(parsed)))
            }
            JournalLookup::DivergenceConflict => Err(TeamLoomError::Conflict(format!(
                "replay journal divergence on task '{task_id}' call '{call_key}'"
            ))),
        }
    }

    /// Commit a deterministic Code-Mode step result to `durable_journal`.
    pub fn commit_journal_entry(
        &self,
        task_id: &str,
        call_key: &str,
        args_json: &serde_json::Value,
        result_json: &serde_json::Value,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        validate_identifier("task_id", task_id)?;
        validate_identifier("call_key", call_key)?;
        let args_hash = nonzero_digest_u64(&serde_json::to_vec(args_json).unwrap_or_default());
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        tx.execute(
            "INSERT INTO durable_journal (task_id, call_key, args_hash_u64, result_json, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                task_id,
                call_key,
                args_hash.to_string(),
                serde_json::to_string(result_json).unwrap_or_else(|_| "null".to_string()),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Compare-And-Set Scrum Kanban (`LAW-03`) & Unified Symphony Orchestrator
    // -------------------------------------------------------------------------

    // The check and write share a transaction, so concurrent archive requests cannot race a CAS.
    fn require_scope_writable_tx(conn: &Connection, scope: &str) -> Result<(), TeamLoomError> {
        let frozen = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM kanban_project_scopes
             JOIN kanban_projects USING (project_id) WHERE scope = ?1 AND frozen = 1)",
            [scope],
            |row| row.get(0),
        )?;
        check_project_write(frozen, false).map_err(TeamLoomError::KanbanViolation)
    }

    /// Atomically add existing scopes to one project and optionally seal it.
    /// A scope cannot be moved out of an archive by attaching it to a different project.
    pub fn bind_kanban_project(
        &self,
        project: &str,
        scopes: &[String],
        freeze: bool,
        now_ms: u64,
    ) -> Result<KanbanProject, TeamLoomError> {
        validate_identifier("project", project)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let frozen = tx
            .query_row(
                "SELECT frozen FROM kanban_projects WHERE project_id = ?1",
                [project],
                |row| row.get::<_, bool>(0),
            )
            .optional()?;
        check_project_write(frozen.unwrap_or(false), false)
            .map_err(TeamLoomError::KanbanViolation)?;
        if scopes.is_empty() && !(freeze && frozen.is_some()) {
            return Err(TeamLoomError::InvalidInput(
                "expected at least one sprint scope".into(),
            ));
        }
        tx.execute(
            "INSERT OR IGNORE INTO kanban_projects (project_id, frozen) VALUES (?1, 0)",
            [project],
        )?;
        for scope in scopes {
            validate_identifier("scope", scope)?;
            let owner: Option<String> = tx
                .query_row(
                    "SELECT p.project_id FROM kanban_sprints AS s
                 LEFT JOIN kanban_project_scopes AS p USING (scope) WHERE s.scope = ?1",
                    [scope],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| TeamLoomError::NotFound(format!("sprint '{scope}'")))?;
            check_project_write(false, owner.as_deref().is_some_and(|id| id != project))
                .map_err(TeamLoomError::KanbanViolation)?;
            tx.execute(
                "INSERT OR IGNORE INTO kanban_project_scopes (scope, project_id) VALUES (?1, ?2)",
                params![scope, project],
            )?;
        }
        if freeze {
            tx.execute(
                "UPDATE kanban_projects SET frozen = 1 WHERE project_id = ?1",
                [project],
            )?;
        }
        let mut stmt =
            tx.prepare("SELECT scope FROM kanban_project_scopes WHERE project_id = ?1")?;
        let scopes = stmt
            .query_map([project], |r| r.get(0))?
            .collect::<Result<BTreeSet<_>, _>>()?;
        drop(stmt);
        Self::append_audit_tx(
            &tx,
            "kanban",
            "operator",
            project,
            serde_json::json!({"action": "bind_project", "scopes": scopes, "frozen": freeze}),
            now_ms,
        )?;
        tx.commit()?;
        Ok(KanbanProject {
            project: project.to_owned(),
            frozen: freeze,
            scopes,
        })
    }

    /// List all named Kanban projects and their explicit sprint bindings.
    pub fn list_kanban_projects(&self) -> Result<Vec<KanbanProject>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT project_id, frozen, scope FROM kanban_projects
             JOIN kanban_project_scopes USING (project_id) ORDER BY project_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut projects = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let project: String = row.get(0)?;
            let frozen = row.get(1)?;
            projects
                .entry(project.clone())
                .or_insert_with(|| KanbanProject {
                    project,
                    frozen,
                    scopes: BTreeSet::new(),
                })
                .scopes
                .insert(row.get(2)?);
        }
        Ok(projects.into_values().collect())
    }

    /// Apply compare-and-set Kanban card updates on `scope` (`step_kanban_cas`).
    pub fn apply_kanban_sprint(
        &self,
        scope: &str,
        expected_version: Option<u64>,
        cards: Vec<KanbanCard>,
        actor: &str,
        now_ms: u64,
    ) -> Result<KanbanMutationResult, TeamLoomError> {
        validate_identifier("scope", scope)?;
        for c in &cards {
            validate_identifier("card_id", &c.card_id)?;
            for pin in &c.pinned_resources {
                crate::resources::validate_pin(pin)?;
            }
            if let Some(kind) = detect_secret_pattern(&c.title) {
                return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                    "card title contains secret ({kind})"
                )));
            }
            if let Some(b) = &c.blocker {
                if let Some(kind) = detect_secret_pattern(b) {
                    return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                        "card blocker contains secret ({kind})"
                    )));
                }
            }
            if let Some(s) = &c.result_summary {
                if let Some(kind) = detect_secret_pattern(s) {
                    return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                        "card result_summary contains secret ({kind})"
                    )));
                }
            }
            if let Some(ev) = &c.evidence_ref {
                if let Some(kind) = detect_secret_pattern(ev) {
                    return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
                        "card evidence_ref contains secret ({kind})"
                    )));
                }
            }
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        Self::require_scope_writable_tx(&tx, scope)?;
        let existing: Option<KanbanSprint> = tx
            .query_row(
                "SELECT sprint_json FROM kanban_sprints WHERE scope = ?1",
                params![scope],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| decode_sprint(&s))
            .transpose()?;

        let mut merged_cards = cards;
        if let Some(ref prev_sprint) = existing {
            for c in &mut merged_cards {
                if let Some(prev_c) = prev_sprint.cards.get(&c.card_id) {
                    if c.title.is_empty() {
                        c.title = prev_c.title.clone();
                    }
                    if c.owner_team.is_none() {
                        c.owner_team = prev_c.owner_team.clone();
                    }
                    if c.pr_number.is_none() {
                        c.pr_number = prev_c.pr_number;
                    }
                    if c.points.is_none() {
                        c.points = prev_c.points;
                    }
                    if c.result_summary.is_none() {
                        c.result_summary = prev_c.result_summary.clone();
                    }
                    if c.evidence_ref.is_none() {
                        c.evidence_ref = prev_c.evidence_ref.clone();
                    }
                }
            }
        }
        for c in &merged_cards {
            if c.title.trim().is_empty() {
                return Err(TeamLoomError::InvalidInput(format!(
                    "card '{}' requires a non-empty title",
                    c.card_id
                )));
            }
        }

        let result = apply_kanban_mutation(
            existing.as_ref(),
            scope,
            expected_version,
            merged_cards,
            now_ms,
        )
        .map_err(TeamLoomError::KanbanViolation)?;

        tx.execute(
            "INSERT INTO kanban_sprints (scope, version, sprint_json, updated_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(scope) DO UPDATE SET
                version = excluded.version,
                sprint_json = excluded.sprint_json,
                updated_ms = excluded.updated_ms",
            params![
                scope,
                i64::try_from(result.sprint.version).unwrap_or(i64::MAX),
                serde_json::to_string(&result.sprint).unwrap_or_else(|_| "{}".to_string()),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        Self::append_audit_tx(
            &tx,
            "kanban",
            actor,
            scope,
            serde_json::json!({
                "version": result.summary.version,
                "done_cards": result.summary.done_cards,
                "live_non_canceled": result.summary.live_non_canceled,
            }),
            now_ms,
        )?;
        tx.commit()?;
        Ok(result)
    }

    /// List all Scrum Kanban sprints.
    pub fn list_kanban_sprints(&self) -> Result<Vec<KanbanSprint>, TeamLoomError> {
        let conn = self.lock_conn()?;
        Self::load_kanban_sprints_tx(&conn)
    }

    fn load_kanban_sprints_tx(conn: &Connection) -> Result<Vec<KanbanSprint>, TeamLoomError> {
        let mut stmt = conn.prepare("SELECT sprint_json FROM kanban_sprints ORDER BY scope ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|r| decode_sprint(&r?)).collect()
    }

    /// Configure or update a Symphony execution pool.
    pub fn upsert_symphony_pool(&self, pool: &SymphonyPoolSpec) -> Result<(), TeamLoomError> {
        validate_identifier("pool_id", &pool.pool_id)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        tx.execute(
            "INSERT INTO symphony_pools (pool_num, pool_id, is_review_pool, budget_cap_ms, used_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(pool_num) DO UPDATE SET
                pool_id = excluded.pool_id,
                is_review_pool = excluded.is_review_pool,
                budget_cap_ms = excluded.budget_cap_ms,
                used_ms = excluded.used_ms",
            params![
                pool.pool_num,
                pool.pool_id,
                i32::from(pool.is_review_pool),
                i64::try_from(pool.budget_cap_ms).unwrap_or(i64::MAX),
                i64::try_from(pool.used_ms).unwrap_or(i64::MAX),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Register an immutable plan. Replaying it must not reset leases or earned points.
    pub fn upsert_symphony_issue(
        &self,
        item: &SymphonyWorkItem,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        validate_identifier("issue_id", &item.issue_id)?;
        for key in &item.dependencies {
            if let Some((scope, card)) = key.split_once('/') {
                validate_identifier("dependency scope", scope)?;
                validate_identifier("dependency card", card)?;
            } else {
                validate_identifier("dependency issue", key)?;
            }
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let previous = match Self::load_symphony_issue_tx(&tx, &item.issue_id) {
            Ok(current) => {
                // An earlier installation may have no registration event. Never overwrite
                // such an item, even if its original plan cannot be reconstructed.
                let initial: Option<String> = tx
                    .query_row(
                        "SELECT json_extract(detail_json, '$.plan_hash') FROM audit_events
                     WHERE category='symphony' AND subject=?1
                     AND json_extract(detail_json, '$.action')='register_symphony_issue'
                     ORDER BY event_seq LIMIT 1",
                        [&item.issue_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                Some(match initial {
                    Some(hash) => hash == sha256_hex(Self::issue_json(item)?.as_bytes()),
                    None => current == *item,
                })
            }
            Err(TeamLoomError::NotFound(_)) => None,
            Err(e) => return Err(e),
        };
        if register_plan(previous, item.builder_pool == item.review_pool)
            .map_err(TeamLoomError::SymphonyViolation)?
        {
            Self::save_issue_tx(
                &tx,
                item,
                "operator",
                "register_symphony_issue",
                item.stored_phase,
                now_ms,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Link a PR once or correct a plan weight before the first worker has claimed it.
    pub fn edit_symphony_issue(
        &self,
        issue_id: &str,
        expected_version: u64,
        linked_pr: Option<u32>,
        weight_points: Option<u32>,
        now_ms: u64,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let mut item = Self::load_symphony_issue_tx(&tx, issue_id)?;
        let link = linked_pr.or(item.linked_pr);
        let weight = weight_points.unwrap_or(item.weight_points);
        if link == item.linked_pr && weight == item.weight_points {
            return Err(TeamLoomError::InvalidInput(
                "no plan change supplied".into(),
            ));
        }
        let state = item.to_formal(Self::issue_circuit_tx(&tx, &item)?);
        item.version = amend_plan(
            state,
            expected_version,
            item.linked_pr.is_some() && link != item.linked_pr,
            weight != item.weight_points,
            item.builder_actor_num.is_some(),
        )
        .map_err(TeamLoomError::SymphonyViolation)?;
        item.linked_pr = link;
        item.is_pr_kind |= link.is_some();
        item.weight_points = weight;
        Self::save_issue_tx(
            &tx,
            &item,
            "operator",
            "edit_symphony_issue",
            state.phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok(item)
    }

    fn issue_json(item: &SymphonyWorkItem) -> Result<String, TeamLoomError> {
        serde_json::to_string(item).map_err(|e| TeamLoomError::Storage(e.to_string()))
    }

    // Keep state and history in the same transaction, including timeout and recovery.
    fn save_issue_tx(
        conn: &Connection,
        item: &SymphonyWorkItem,
        actor: &str,
        action: &str,
        phase: SymphonyPhase,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        let raw = Self::issue_json(item)?;
        let mut detail = serde_json::json!({
            "action": action, "effective_phase": format_symphony_phase(phase),
            "version": item.version, "linked_pr": item.linked_pr, "weight_points": item.weight_points,
        });
        let sql = if action == "register_symphony_issue" {
            detail["plan_hash"] = sha256_hex(raw.as_bytes()).into();
            "INSERT INTO symphony_issues (item_json, updated_ms, issue_id) VALUES (?1, ?2, ?3)"
        } else {
            "UPDATE symphony_issues SET item_json = ?1, updated_ms = ?2 WHERE issue_id = ?3"
        };
        conn.execute(
            sql,
            params![
                raw,
                i64::try_from(now_ms).unwrap_or(i64::MAX),
                item.issue_id
            ],
        )?;
        Self::append_audit_tx(conn, "symphony", actor, &item.issue_id, detail, now_ms)
    }

    fn issue_circuit_tx(
        conn: &Connection,
        item: &SymphonyWorkItem,
    ) -> Result<Option<CircuitState>, TeamLoomError> {
        let Some(pr) = item.linked_pr else {
            return Ok(None);
        };
        match Self::load_circuit_full_tx(conn, pr) {
            Ok(circuit) => Ok(Some(circuit.formal)),
            Err(TeamLoomError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    // Pre-upgrade claims also recorded the team name and effective phase. Reading that
    // append-only history avoids both a second builder ledger and a last-builder-only check.
    fn check_reviewer_tx(
        conn: &Connection,
        item: &SymphonyWorkItem,
        actor: u32,
        linked: Option<CircuitState>,
    ) -> Result<u32, TeamLoomError> {
        let mut stmt = conn.prepare(
            "SELECT t.team_num FROM audit_events a JOIN teams t ON t.team_name=a.actor
             WHERE a.category='symphony' AND a.subject=?1
             AND json_extract(a.detail_json,'$.action')='claim_symphony_issue'
             AND json_extract(a.detail_json,'$.effective_phase') IN ('prepare','join')
             UNION SELECT team_num FROM teams WHERE team_num=?2",
        )?;
        let builders = stmt
            .query_map(params![item.issue_id, item.builder_actor_num], |r| {
                r.get::<_, u32>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        independent_reviewer(actor, &builders, linked.map(|c| c.owner_team))
            .map_err(TeamLoomError::SymphonyViolation)
    }

    /// Load an existing Symphony work item by `issue_id`.
    pub fn get_symphony_issue(&self, issue_id: &str) -> Result<SymphonyWorkItem, TeamLoomError> {
        let conn = self.lock_conn()?;
        Self::load_symphony_issue_tx(&conn, issue_id)
    }

    /// Claim an eligible Symphony issue into `Active` with a fenced lease (`check_dispatch_eligibility`).
    pub fn claim_symphony_issue(
        &self,
        issue_id: &str,
        holder_team: &str,
        ceilings: CapacityCeilings,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<(SymphonyWorkItem, SymphonyPhase), TeamLoomError> {
        validate_identifier("issue_id", issue_id)?;
        validate_identifier("holder_team", holder_team)?;
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;

        let mode_str: String =
            tx.query_row("SELECT project_mode FROM meta WHERE id = 1", [], |r| {
                r.get(0)
            })?;
        let mode = if mode_str.eq_ignore_ascii_case("frozen") {
            ProjectMode::Frozen
        } else {
            ProjectMode::ActiveBuild
        };

        let holder_snap = Self::load_seat_snapshot_tx(&tx, holder_team)?;
        let sprints = Self::load_kanban_sprints_tx(&tx)?;
        let schedule = Schedule::load(&tx, mode, ceilings, &sprints, now_ms)?;
        let (item, state) = schedule
            .items
            .iter()
            .find(|(i, _)| i.issue_id == issue_id)
            .ok_or_else(|| {
                TeamLoomError::NotFound(format!("symphony issue '{issue_id}' not found"))
            })?;
        schedule
            .evaluate(item, *state)
            .1
            .map_err(TeamLoomError::SymphonyViolation)?;
        let eff_phase = state.phase;
        let mut item = item.clone();
        item.stage = SymphonyStage::Active;
        item.version = item.version.saturating_add(1);
        item.holder_team = Some(holder_team.to_string());
        if matches!(eff_phase, SymphonyPhase::Prepare | SymphonyPhase::Join) {
            item.builder_actor_num = Some(holder_snap.team_id);
        } else {
            Self::check_reviewer_tx(
                &tx,
                &item,
                holder_snap.team_id,
                Self::issue_circuit_tx(&tx, &item)?,
            )?;
        }
        item.claimed_at_ms = Some(now_ms);
        item.lease_expires_ms = Some(now_ms.saturating_add(lease_ms.max(1)));

        Self::save_issue_tx(
            &tx,
            &item,
            holder_team,
            "claim_symphony_issue",
            eff_phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok((item, eff_phase))
    }

    // Every lease releases its reserved time exactly once on completion, recovery or acceptance.
    fn charge_pool_tx(
        conn: &Connection,
        item: &SymphonyWorkItem,
        phase: SymphonyPhase,
        elapsed_ms: u64,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        let pool =
            teamloom_formal::symphony::pool_for_phase(item.builder_pool, item.review_pool, phase);
        let measured = now_ms
            .saturating_sub(item.claimed_at_ms.unwrap_or(now_ms))
            .max(elapsed_ms)
            .max(1);
        conn.execute(
            "UPDATE symphony_pools SET used_ms = used_ms + MIN(?1, 9223372036854775807 - used_ms) WHERE pool_num = ?2",
            params![i64::try_from(measured).unwrap_or(i64::MAX), pool],
        )?;
        Ok(())
    }

    /// Advance an `Active` Symphony work item to its next stored phase (`next_symphony_phase`).
    pub fn complete_symphony_phase(
        &self,
        issue_id: &str,
        expected_version: u64,
        elapsed_ms: u64,
        now_ms: u64,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        let holder = self.get_symphony_issue(issue_id)?.holder_team.ok_or(
            TeamLoomError::SymphonyViolation(SymphonyError::LeaseNotHeld),
        )?;
        self.complete_symphony_phase_as(issue_id, expected_version, &holder, elapsed_ms, now_ms)
    }

    /// Complete as the authenticated holder, checking identity and deadline under the write lock.
    pub fn complete_symphony_phase_as(
        &self,
        issue_id: &str,
        expected_version: u64,
        holder: &str,
        elapsed_ms: u64,
        now_ms: u64,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let mut item = Self::load_symphony_issue_tx(&tx, issue_id)?;
        let linked = Self::issue_circuit_tx(&tx, &item)?;
        let state = item.to_formal(linked);
        check_submission(
            state,
            expected_version,
            item.holder_team.as_deref() == Some(holder),
            now_ms,
        )
        .map_err(TeamLoomError::SymphonyViolation)?;
        let eff_phase = state.phase;
        if !matches!(eff_phase, SymphonyPhase::Prepare | SymphonyPhase::Join) {
            let reviewer = Self::load_seat_snapshot_tx(&tx, holder)?;
            Self::check_reviewer_tx(&tx, &item, reviewer.team_id, linked)?;
        }
        let next = next_symphony_phase(state.is_pr_kind, eff_phase).ok_or(
            TeamLoomError::SymphonyViolation(SymphonyError::InvalidTransition),
        )?;
        Self::charge_pool_tx(&tx, &item, eff_phase, elapsed_ms, now_ms)?;
        item.stored_phase = next;
        item.stage = SymphonyStage::Backlog;
        item.holder_team = None;
        item.claimed_at_ms = None;
        item.lease_expires_ms = None;
        item.version = item.version.saturating_add(1);
        Self::save_issue_tx(
            &tx,
            &item,
            holder,
            "complete_symphony_phase",
            eff_phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok(item)
    }

    /// Fence expired Symphony leases into `Uncertain` (`check_lease_timeout`), preventing duplicate
    /// offers until `recover_symphony_issue` verifies worker termination!
    pub fn sweep_symphony_timeouts(&self, now_ms: u64) -> Result<Vec<String>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let items = Self::load_all_symphony_issues_tx(&tx)?;
        let mut fenced = Vec::new();
        for mut item in items {
            let linked = Self::issue_circuit_tx(&tx, &item)?;
            let (next_formal, timed_out) = check_lease_timeout(item.to_formal(linked), now_ms)
                .map_err(TeamLoomError::SymphonyViolation)?;
            if timed_out {
                item.stage = next_formal.stage;
                item.version = next_formal.version;
                Self::save_issue_tx(
                    &tx,
                    &item,
                    "system",
                    "sweep_symphony_timeouts",
                    next_formal.phase,
                    now_ms,
                )?;
                fenced.push(item.issue_id);
            }
        }
        tx.commit()?;
        Ok(fenced)
    }

    /// Recover an `Uncertain` Symphony work item back to `Backlog` after verifying termination (`step_recover_uncertain`).
    pub fn recover_symphony_issue(
        &self,
        issue_id: &str,
        expected_version: u64,
        termination_verified: bool,
        now_ms: u64,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        self.recover_symphony_issue_as(
            "operator",
            issue_id,
            expected_version,
            termination_verified,
            now_ms,
        )
    }

    /// Record the acting supervisor along with the item transition.
    pub fn recover_symphony_issue_as(
        &self,
        actor: &str,
        issue_id: &str,
        expected_version: u64,
        termination_verified: bool,
        now_ms: u64,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let mut item = Self::load_symphony_issue_tx(&tx, issue_id)?;
        let linked = Self::issue_circuit_tx(&tx, &item)?;
        let recovered = step_recover_uncertain(
            item.to_formal(linked),
            expected_version,
            termination_verified,
        )
        .map_err(TeamLoomError::SymphonyViolation)?;
        Self::charge_pool_tx(&tx, &item, recovered.phase, 0, now_ms)?;
        item.claimed_at_ms = None;
        item.stage = recovered.stage;
        item.version = recovered.version;
        item.lease_expires_ms = None;
        item.holder_team = None;
        Self::save_issue_tx(
            &tx,
            &item,
            actor,
            "recover_symphony_issue",
            recovered.phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok(item)
    }

    /// Accept an `Active` Symphony work item in phase `Accept` (`step_accept_issue`), verifying
    /// `builder_actor != reviewer_actor` and crediting story points.
    pub fn accept_symphony_issue(
        &self,
        issue_id: &str,
        expected_version: u64,
        reviewer_team: &str,
        now_ms: u64,
    ) -> Result<(SymphonyWorkItem, u32), TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let reviewer_snap = Self::load_seat_snapshot_tx(&tx, reviewer_team)?;
        let mut item = Self::load_symphony_issue_tx(&tx, issue_id)?;
        let linked = Self::issue_circuit_tx(&tx, &item)?;
        let cur_pts: u32 =
            tx.query_row("SELECT project_points FROM meta WHERE id = 1", [], |r| {
                r.get(0)
            })?;
        let state = item.to_formal(linked);
        check_submission(
            state,
            expected_version,
            item.holder_team.as_deref() == Some(reviewer_team),
            now_ms,
        )
        .map_err(TeamLoomError::SymphonyViolation)?;
        let builder_num = Self::check_reviewer_tx(&tx, &item, reviewer_snap.team_id, linked)?;
        let (accepted_formal, next_pts) = step_accept_issue(
            state,
            expected_version,
            builder_num,
            reviewer_snap.team_id,
            cur_pts,
        )
        .map_err(TeamLoomError::SymphonyViolation)?;

        Self::charge_pool_tx(&tx, &item, accepted_formal.phase, 0, now_ms)?;
        item.claimed_at_ms = None;
        item.holder_team = None;
        item.stage = accepted_formal.stage;
        item.accepted = accepted_formal.accepted;
        item.lease_expires_ms = None;
        item.version = accepted_formal.version;

        tx.execute(
            "UPDATE meta SET project_points = ?1 WHERE id = 1",
            params![next_pts],
        )?;
        Self::save_issue_tx(
            &tx,
            &item,
            reviewer_team,
            "accept_symphony_issue",
            accepted_formal.phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok((item, next_pts))
    }

    /// Invalidate a previously accepted Symphony issue (`step_invalidate_acceptance`) and deduct points.
    pub fn invalidate_symphony_issue(
        &self,
        issue_id: &str,
        expected_version: u64,
        now_ms: u64,
    ) -> Result<(SymphonyWorkItem, u32), TeamLoomError> {
        self.invalidate_symphony_issue_as("operator", issue_id, expected_version, now_ms)
    }

    /// Record the acting supervisor along with the item transition.
    pub fn invalidate_symphony_issue_as(
        &self,
        actor: &str,
        issue_id: &str,
        expected_version: u64,
        now_ms: u64,
    ) -> Result<(SymphonyWorkItem, u32), TeamLoomError> {
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let mut item = Self::load_symphony_issue_tx(&tx, issue_id)?;
        let linked = Self::issue_circuit_tx(&tx, &item)?;
        let cur_pts: u32 =
            tx.query_row("SELECT project_points FROM meta WHERE id = 1", [], |r| {
                r.get(0)
            })?;
        let (inv_formal, next_pts) =
            step_invalidate_acceptance(item.to_formal(linked), expected_version, cur_pts)
                .map_err(TeamLoomError::SymphonyViolation)?;

        item.stage = inv_formal.stage;
        item.accepted = inv_formal.accepted;
        item.version = inv_formal.version;

        tx.execute(
            "UPDATE meta SET project_points = ?1 WHERE id = 1",
            params![next_pts],
        )?;
        Self::save_issue_tx(
            &tx,
            &item,
            actor,
            "invalidate_symphony_issue",
            inv_formal.phase,
            now_ms,
        )?;
        tx.commit()?;
        Ok((item, next_pts))
    }

    // -------------------------------------------------------------------------
    // Browser 12-Hex One-Time Pairing, Audit Event Cursor (`N9`), & Snapshot
    // -------------------------------------------------------------------------

    /// Issue a 12-character lowercase hexadecimal one-time pairing code for `/board`.
    pub fn create_board_pairing_code(&self, now_ms: u64) -> Result<String, TeamLoomError> {
        let raw = sha256_hex(Uuid::new_v4().as_bytes());
        let code = raw[..12].to_string();
        let expires_ms = now_ms.saturating_add(600_000);
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        tx.execute(
            "INSERT INTO browser_pairings (code_12hex, approved, session_token_sha256, expires_ms)
             VALUES (?1, 0, NULL, ?2)",
            params![code, i64::try_from(expires_ms).unwrap_or(i64::MAX)],
        )?;
        tx.commit()?;
        Ok(code)
    }

    /// Operator CLI approval of a pending 12-hex `/board` pairing code, minting a read-only session token.
    pub fn approve_board_pairing_code(
        &self,
        code_12hex: &str,
        now_ms: u64,
    ) -> Result<String, TeamLoomError> {
        if code_12hex.len() != 12
            || !code_12hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(TeamLoomError::InvalidInput(
                "pairing code must be 12 lowercase hex characters".to_string(),
            ));
        }
        let conn = self.lock_conn()?;
        let tx = self.transaction(&conn)?;
        let row: Option<(i32, i64)> = tx
            .query_row(
                "SELECT approved, expires_ms FROM browser_pairings WHERE code_12hex = ?1",
                params![code_12hex],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((approved, exp_i)) = row else {
            return Err(TeamLoomError::NotFound(
                "pairing code not found".to_string(),
            ));
        };
        let exp = u64::try_from(exp_i).unwrap_or(0);
        if approved != 0 || now_ms >= exp {
            return Err(TeamLoomError::Conflict(
                "pairing code expired or already consumed".to_string(),
            ));
        }
        let session_token = format!("tlb_{}", Uuid::new_v4().simple());
        let session_hash = sha256_hex(session_token.as_bytes());
        let session_exp = now_ms.saturating_add(86_400_000);
        tx.execute(
            "UPDATE browser_pairings
             SET approved = 1, session_token_sha256 = ?1, expires_ms = ?2
             WHERE code_12hex = ?3",
            params![
                session_hash,
                i64::try_from(session_exp).unwrap_or(i64::MAX),
                code_12hex,
            ],
        )?;
        tx.commit()?;
        Ok(session_token)
    }

    /// Validate a read-only browser `/board` session token.
    pub fn verify_board_session(
        &self,
        raw_session_token: &str,
        now_ms: u64,
    ) -> Result<bool, TeamLoomError> {
        if raw_session_token.is_empty() {
            return Ok(false);
        }
        let digest = sha256_hex(raw_session_token.as_bytes());
        let conn = self.lock_conn()?;
        let exp_opt: Option<i64> = conn
            .query_row(
                "SELECT expires_ms FROM browser_pairings
                 WHERE approved = 1 AND session_token_sha256 = ?1",
                params![digest],
                |r| r.get(0),
            )
            .optional()?;
        Ok(exp_opt
            .and_then(|v| u64::try_from(v).ok())
            .is_some_and(|exp| now_ms < exp))
    }

    /// Query incremental append-only `audit_events` strictly after `since_seq` (`N9`).
    pub fn list_audit_events(
        &self,
        since_seq: u64,
        limit: usize,
    ) -> Result<Vec<AuditEvent>, TeamLoomError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT event_seq, category, actor, subject, detail_json, created_ms
             FROM audit_events WHERE event_seq > ?1 ORDER BY event_seq ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![
                i64::try_from(since_seq).unwrap_or(0),
                i64::try_from(limit.clamp(1, 1000)).unwrap_or(100),
            ],
            |r| {
                let seq_i: i64 = r.get(0)?;
                let det_s: String = r.get(4)?;
                let ts_i: i64 = r.get(5)?;
                Ok(AuditEvent {
                    event_seq: u64::try_from(seq_i).unwrap_or(0),
                    category: r.get(1)?,
                    actor: r.get(2)?,
                    subject: r.get(3)?,
                    detail: serde_json::from_str(&det_s).unwrap_or(serde_json::Value::Null),
                    created_ms: u64::try_from(ts_i).unwrap_or(0),
                })
            },
        )?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Collect a complete read-only `SystemStatusSnapshot` for CLI telemetry, Tern cockpit, and `/board`.
    pub fn status_snapshot(&self, now_ms: u64) -> Result<SystemStatusSnapshot, TeamLoomError> {
        let teams = self.list_seats(now_ms)?;
        let pr_circuits = self.list_pr_circuits()?;
        let kanban_projects = self.list_kanban_projects()?;

        let laws = self.list_laws()?;
        let conn = self.lock_conn()?;
        let (leader_epoch, project_points, project_mode): (u64, u32, String) = conn.query_row(
            "SELECT leader_epoch, project_points, project_mode FROM meta WHERE id = 1",
            [],
            |r| {
                let ep: i64 = r.get(0)?;
                Ok((u64::try_from(ep).unwrap_or(1), r.get(1)?, r.get(2)?))
            },
        )?;
        let kanban_sprints = Self::load_kanban_sprints_tx(&conn)?;
        let mode = if project_mode.eq_ignore_ascii_case("frozen") {
            ProjectMode::Frozen
        } else {
            ProjectMode::ActiveBuild
        };
        let dispatch = Schedule::load(
            &conn,
            mode,
            teamloom_symphony::WorkflowPolicy::default().formal_ceilings(),
            &kanban_sprints,
            now_ms,
        )?;
        let schedule = dispatch.view(&kanban_sprints);
        let symphony_issues = dispatch
            .items
            .into_iter()
            .map(|(item, state)| (item, format_symphony_phase(state.phase).to_string()))
            .collect();
        let total_a2a: i64 =
            conn.query_row("SELECT COUNT(*) FROM a2a_messages", [], |r| r.get(0))?;
        let unread_a2a: i64 = conn.query_row(
            "SELECT COUNT(*) FROM a2a_messages WHERE durably_settled = 0 AND expires_ms > ?1",
            params![i64::try_from(now_ms).unwrap_or(0)],
            |r| r.get(0),
        )?;
        let retro =
            crate::retro::Retro::load(&conn, &pr_circuits, &kanban_sprints, &kanban_projects)?;
        Ok(SystemStatusSnapshot {
            retro,
            leader_epoch,
            project_mode,
            project_points,
            teams,
            pr_circuits,
            kanban_sprints,
            kanban_projects,
            symphony_issues,
            schedule,
            laws,
            total_a2a_messages: u64::try_from(total_a2a).unwrap_or(0),
            unread_a2a_messages: u64::try_from(unread_a2a).unwrap_or(0),
        })
    }

    // -------------------------------------------------------------------------
    // Internal transactional loaders
    // -------------------------------------------------------------------------

    fn active_role_holder_tx(
        conn: &Connection,
        role_str: &str,
        now_ms: u64,
    ) -> Result<Option<u32>, TeamLoomError> {
        let mut stmt = conn.prepare(
            "SELECT team_num, state, quota_until_ms, quota_parse_failed
             FROM teams WHERE role = ?1 ORDER BY epoch DESC, team_num ASC",
        )?;
        let rows = stmt.query_map(params![role_str], |r| {
            let n: u32 = r.get(0)?;
            let st: String = r.get(1)?;
            let q: Option<i64> = r.get(2)?;
            let qf: i32 = r.get(3)?;
            Ok((n, st, q, qf))
        })?;
        for r in rows {
            let (num, st_raw, q_i, qf) = r?;
            let st = parse_seat_state(&st_raw).unwrap_or(SeatState::Idle);
            let eff =
                effective_seat_state(st, q_i.and_then(|v| u64::try_from(v).ok()), qf != 0, now_ms);
            if !matches!(eff, SeatState::Paused | SeatState::Retired) {
                return Ok(Some(num));
            }
        }
        Ok(None)
    }

    fn is_active_role_holder_tx(
        conn: &Connection,
        team_num: u32,
        role: ActorRole,
        now_ms: u64,
    ) -> Result<bool, TeamLoomError> {
        if !matches!(role, ActorRole::PmHeader | ActorRole::PmPair) {
            return Ok(false);
        }
        Ok(Self::active_role_holder_tx(conn, format_actor_role(role), now_ms)? == Some(team_num))
    }

    fn resolve_actor_tx(
        conn: &Connection,
        caller_team: Option<&str>,
        caller_is_operator: bool,
    ) -> Result<(u32, ActorRole), TeamLoomError> {
        if caller_is_operator {
            return Ok((0, ActorRole::Operator));
        }
        let Some(name) = caller_team else {
            return Err(TeamLoomError::Unauthorized(
                "missing caller team identity".to_string(),
            ));
        };
        let snap = Self::load_seat_snapshot_tx(conn, name)?;
        Ok((snap.team_id, snap.role))
    }

    fn load_seat_tx(
        conn: &Connection,
        team_name: &str,
        now_ms: u64,
    ) -> Result<SeatRecord, TeamLoomError> {
        conn.query_row(
            "SELECT team_num, team_name, role, host, client, session_id, pane_id, worktree,
                    state, quota_until_ms, quota_parse_failed, epoch, updated_ms
             FROM teams WHERE team_name = ?1",
            params![team_name],
            |r| {
                let raw_state: String = r.get(8)?;
                let q_ms: Option<i64> = r.get(9)?;
                let q_fail: i32 = r.get(10)?;
                let epoch_i: i64 = r.get(11)?;
                let upd_i: i64 = r.get(12)?;
                let parsed_state = parse_seat_state(&raw_state).unwrap_or(SeatState::Idle);
                let q_u64 = q_ms.and_then(|v| u64::try_from(v).ok());
                let eff = effective_seat_state(parsed_state, q_u64, q_fail != 0, now_ms);
                Ok(SeatRecord {
                    team_num: r.get(0)?,
                    team_name: r.get(1)?,
                    role: r.get(2)?,
                    host: r.get(3)?,
                    client: r.get(4)?,
                    session_id: r.get(5)?,
                    pane_id: r.get(6)?,
                    worktree: r.get(7)?,
                    state: format_seat_state(eff).to_string(),
                    quota_until_ms: q_u64,
                    epoch: u64::try_from(epoch_i).unwrap_or(1),
                    updated_ms: u64::try_from(upd_i).unwrap_or(0),
                })
            },
        )
        .optional()?
        .ok_or_else(|| TeamLoomError::NotFound(format!("seat '{team_name}' not found")))
    }

    fn load_seat_snapshot_tx(
        conn: &Connection,
        team_name: &str,
    ) -> Result<SeatSnapshot, TeamLoomError> {
        let row: Option<(u32, String, String, Option<i64>, i32, i64)> = conn
            .query_row(
                "SELECT team_num, role, state, quota_until_ms, quota_parse_failed, epoch
                 FROM teams WHERE team_name = ?1",
                params![team_name],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((num, role_s, st_s, q_i, qf, ep_i)) = row else {
            return Err(TeamLoomError::NotFound(format!(
                "registered seat '{team_name}' not found"
            )));
        };
        Ok(SeatSnapshot {
            team_id: num,
            role: parse_actor_role(&role_s)?,
            state: parse_seat_state(&st_s)?,
            quota_until_ms: q_i.and_then(|v| u64::try_from(v).ok()),
            quota_parse_failed: qf != 0,
            epoch: u64::try_from(ep_i).unwrap_or(1),
        })
    }

    fn resolve_envelope_target_tx(
        conn: &Connection,
        msg: &A2aMessageRecord,
    ) -> Result<EnvelopeTarget, TeamLoomError> {
        if msg.target_kind == "role" {
            Ok(EnvelopeTarget::RoleSeat(parse_actor_role(
                &msg.target_value,
            )?))
        } else {
            let snap = Self::load_seat_snapshot_tx(conn, &msg.target_value)?;
            Ok(EnvelopeTarget::DirectTeam(snap.team_id))
        }
    }

    fn load_a2a_by_id_tx(
        conn: &Connection,
        msg_id: &str,
    ) -> Result<A2aMessageRecord, TeamLoomError> {
        conn.query_row(
            "SELECT seq, msg_id, thread_id, in_reply_to, from_team, target_kind, target_value,
                    kind, idempotency_key, subject, body_en, attachments_json, envelope_sha256,
                    status, durably_settled, lease_until_ms, expires_ms, wake_pending,
                    replied_msg_id, created_ms
             FROM a2a_messages WHERE msg_id = ?1",
            params![msg_id],
            |r| {
                let seq_i: i64 = r.get(0)?;
                let att_s: String = r.get(11)?;
                let settled_i: i32 = r.get(14)?;
                let lease_i: Option<i64> = r.get(15)?;
                let exp_i: i64 = r.get(16)?;
                let wake_i: i32 = r.get(17)?;
                let created_i: i64 = r.get(19)?;
                Ok(A2aMessageRecord {
                    seq: u64::try_from(seq_i).unwrap_or(0),
                    msg_id: r.get(1)?,
                    thread_id: r.get(2)?,
                    in_reply_to: r.get(3)?,
                    from_team: r.get(4)?,
                    target_kind: r.get(5)?,
                    target_value: r.get(6)?,
                    kind: r.get(7)?,
                    idempotency_key: r.get(8)?,
                    subject: r.get(9)?,
                    body_en: r.get(10)?,
                    attachments: serde_json::from_str(&att_s).unwrap_or_default(),
                    envelope_sha256: r.get(12)?,
                    status: r.get(13)?,
                    durably_settled: settled_i != 0,
                    lease_until_ms: lease_i.and_then(|v| u64::try_from(v).ok()),
                    expires_ms: u64::try_from(exp_i).unwrap_or(0),
                    wake_pending: wake_i != 0,
                    replied_msg_id: r.get(18)?,
                    created_ms: u64::try_from(created_i).unwrap_or(0),
                })
            },
        )
        .optional()?
        .ok_or_else(|| TeamLoomError::NotFound(format!("A2A message '{msg_id}' not found")))
    }

    #[allow(clippy::too_many_arguments)]
    fn save_circuit_tx(
        conn: &Connection,
        pr_number: u32,
        owner_team: &str,
        head_sha: &str,
        base_sha: &str,
        patch_hash: &str,
        verifier_team_name: Option<&str>,
        delivery_team_name: Option<&str>,
        residual_patch_hash: Option<&str>,
        merge_commit_sha: Option<&str>,
        st: CircuitState,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        conn.execute(
            "INSERT INTO pr_circuits (
                pr_number, owner_team_num, owner_team, head_sha, base_sha, patch_hash,
                head_id, base_id, patch_id, objection_count, round_has_objection,
                max_objections, judge_grants_used, max_judge_grants, status, ci_state,
                verifier_team_num, verifier_team, verifier_verdict,
                delivery_team_num, delivery_team, delivery_verdict,
                override_objection_granted, residual_accepted_patch_id,
                residual_accepted_patch_hash, merge_commit_sha, merge_commit_id,
                merge_conformity, updated_ms
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15, ?16,
                ?17, ?18, ?19,
                ?20, ?21, ?22,
                ?23, ?24,
                ?25, ?26, ?27,
                ?28, ?29
             )
             ON CONFLICT(pr_number) DO UPDATE SET
                head_sha = excluded.head_sha,
                base_sha = excluded.base_sha,
                patch_hash = excluded.patch_hash,
                head_id = excluded.head_id,
                base_id = excluded.base_id,
                patch_id = excluded.patch_id,
                objection_count = excluded.objection_count,
                round_has_objection = excluded.round_has_objection,
                max_objections = excluded.max_objections,
                judge_grants_used = excluded.judge_grants_used,
                max_judge_grants = excluded.max_judge_grants,
                status = excluded.status,
                ci_state = excluded.ci_state,
                verifier_team_num = excluded.verifier_team_num,
                verifier_team = excluded.verifier_team,
                verifier_verdict = excluded.verifier_verdict,
                delivery_team_num = excluded.delivery_team_num,
                delivery_team = excluded.delivery_team,
                delivery_verdict = excluded.delivery_verdict,
                override_objection_granted = excluded.override_objection_granted,
                residual_accepted_patch_id = excluded.residual_accepted_patch_id,
                residual_accepted_patch_hash = excluded.residual_accepted_patch_hash,
                merge_commit_sha = excluded.merge_commit_sha,
                merge_commit_id = excluded.merge_commit_id,
                merge_conformity = excluded.merge_conformity,
                updated_ms = excluded.updated_ms",
            params![
                pr_number,
                st.owner_team,
                owner_team,
                head_sha,
                base_sha,
                patch_hash,
                st.head_id.to_string(),
                st.base_id.to_string(),
                st.patch_id.to_string(),
                st.objection_count,
                i32::from(st.round_has_objection),
                st.max_objections,
                st.judge_grants_used,
                st.max_judge_grants,
                format_circuit_status(st.status),
                format_ci_state(st.ci_state),
                st.verifier_team,
                verifier_team_name,
                format_gate_verdict(st.verifier_verdict),
                st.delivery_team,
                delivery_team_name,
                format_gate_verdict(st.delivery_verdict),
                st.override_objection_granted,
                st.residual_accepted_patch_id.map(|v| v.to_string()),
                residual_patch_hash,
                merge_commit_sha,
                st.merge_commit_id.map(|v| v.to_string()),
                st.merge_conformity.map(format_merge_conformity),
                i64::try_from(now_ms).unwrap_or(i64::MAX),
            ],
        )?;
        Ok(())
    }

    fn load_circuit_record_tx(
        conn: &Connection,
        pr_number: u32,
    ) -> Result<PrCircuitRecord, TeamLoomError> {
        Ok(Self::load_circuit_full_tx(conn, pr_number)?.record)
    }

    fn load_circuit_full_tx(
        conn: &Connection,
        pr_number: u32,
    ) -> Result<LoadedCircuit, TeamLoomError> {
        conn.query_row(
            "SELECT owner_team_num, owner_team, head_sha, base_sha, patch_hash,
                    head_id, base_id, patch_id, objection_count, round_has_objection,
                    max_objections, judge_grants_used, max_judge_grants, status, ci_state,
                    verifier_team_num, verifier_team, verifier_verdict,
                    delivery_team_num, delivery_team, delivery_verdict,
                    override_objection_granted, residual_accepted_patch_id,
                    residual_accepted_patch_hash, merge_commit_sha, merge_commit_id,
                    merge_conformity, updated_ms
             FROM pr_circuits WHERE pr_number = ?1",
            params![pr_number],
            |r| {
                let head_id_s: String = r.get(5)?;
                let base_id_s: String = r.get(6)?;
                let patch_id_s: String = r.get(7)?;
                let round_obj_i: i32 = r.get(9)?;
                let status_s: String = r.get(13)?;
                let ci_s: String = r.get(14)?;
                let ver_v_s: String = r.get(17)?;
                let del_v_s: String = r.get(20)?;
                let res_id_s: Option<String> = r.get(22)?;
                let m_id_s: Option<String> = r.get(25)?;
                let m_conf_s: Option<String> = r.get(26)?;
                let upd_i: i64 = r.get(27)?;

                let formal = CircuitState {
                    head_id: head_id_s.parse::<u64>().unwrap_or(1),
                    base_id: base_id_s.parse::<u64>().unwrap_or(1),
                    patch_id: patch_id_s.parse::<u64>().unwrap_or(1),
                    owner_team: r.get(0)?,
                    objection_count: r.get(8)?,
                    round_has_objection: round_obj_i != 0,
                    max_objections: r.get(10)?,
                    judge_grants_used: r.get(11)?,
                    max_judge_grants: r.get(12)?,
                    status: parse_circuit_status(&status_s),
                    ci_state: parse_ci_state(&ci_s).unwrap_or(CiState::Pending),
                    verifier_team: r.get(15)?,
                    verifier_verdict: parse_gate_verdict(&ver_v_s).unwrap_or(GateVerdict::Pending),
                    delivery_team: r.get(18)?,
                    delivery_verdict: parse_gate_verdict(&del_v_s).unwrap_or(GateVerdict::Pending),
                    override_objection_granted: r.get(21)?,
                    residual_accepted_patch_id: res_id_s.and_then(|s| s.parse::<u64>().ok()),
                    merge_commit_id: m_id_s.and_then(|s| s.parse::<u64>().ok()),
                    merge_conformity: m_conf_s.as_deref().and_then(parse_merge_conformity),
                };

                let record = PrCircuitRecord {
                    pr_number,
                    owner_team: r.get(1)?,
                    head_sha: r.get(2)?,
                    base_sha: r.get(3)?,
                    patch_hash: r.get(4)?,
                    objection_count: formal.objection_count,
                    round_has_objection: formal.round_has_objection,
                    max_objections: formal.max_objections,
                    judge_grants_used: formal.judge_grants_used,
                    max_judge_grants: formal.max_judge_grants,
                    status: status_s,
                    ci_state: ci_s,
                    verifier_team: r.get(16)?,
                    verifier_verdict: ver_v_s,
                    delivery_team: r.get(19)?,
                    delivery_verdict: del_v_s,
                    override_objection_granted: formal.override_objection_granted,
                    residual_accepted_patch_hash: r.get(23)?,
                    merge_commit_sha: r.get(24)?,
                    merge_conformity: m_conf_s,
                    updated_ms: u64::try_from(upd_i).unwrap_or(0),
                };
                Ok(LoadedCircuit { formal, record })
            },
        )
        .optional()?
        .ok_or_else(|| TeamLoomError::NotFound(format!("PR #{pr_number} circuit not found")))
    }

    fn sweep_task_deadline_tx(
        conn: &Connection,
        task_id: &str,
        now_ms: u64,
    ) -> Result<(), TeamLoomError> {
        let row: Option<(String, Option<i64>, String)> = conn
            .query_row(
                "SELECT status, wait_until_ms, wait_signals_json FROM durable_tasks WHERE task_id = ?1",
                params![task_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((st, Some(until_i), sig_s)) = row {
            let until = u64::try_from(until_i).unwrap_or(0);
            if st == "sleeping" && now_ms >= until {
                let sigs: Vec<(String, String)> = serde_json::from_str(&sig_s).unwrap_or_default();
                for (sname, skey) in sigs {
                    conn.execute(
                        "INSERT INTO durable_signals (
                            task_id, signal_name, signal_key, slot_state, payload_json, value_hash_u64, updated_ms
                         ) VALUES (?1, ?2, ?3, 'expired', 'null', '1', ?4)
                         ON CONFLICT(task_id, signal_name, signal_key) DO UPDATE SET
                            slot_state = CASE WHEN slot_state = 'absent' THEN 'expired' ELSE slot_state END,
                            updated_ms = excluded.updated_ms",
                        params![
                            task_id,
                            sname,
                            skey,
                            i64::try_from(now_ms).unwrap_or(i64::MAX),
                        ],
                    )?;
                }
                conn.execute(
                    "UPDATE durable_tasks
                     SET status = 'runnable', wait_policy = NULL, wait_signals_json = '[]',
                         wait_until_ms = NULL, last_wake_kind = 'deadline_expired', updated_ms = ?1
                     WHERE task_id = ?2",
                    params![i64::try_from(now_ms).unwrap_or(i64::MAX), task_id],
                )?;
            }
        }
        Ok(())
    }

    fn load_durable_task_tx(
        conn: &Connection,
        task_id: &str,
    ) -> Result<DurableTaskRecord, TeamLoomError> {
        let mut stmt = conn.prepare(
            "SELECT signal_name, signal_key, slot_state, payload_json
             FROM durable_signals WHERE task_id = ?1 ORDER BY updated_ms ASC",
        )?;
        let payloads: Vec<serde_json::Value> = stmt
            .query_map(params![task_id], |r| {
                let sn: String = r.get(0)?;
                let sk: String = r.get(1)?;
                let st: String = r.get(2)?;
                let pj: String = r.get(3)?;
                let val: serde_json::Value =
                    serde_json::from_str(&pj).unwrap_or(serde_json::Value::Null);
                Ok(serde_json::json!({
                    "signal_name": sn,
                    "signal_key": sk,
                    "slot_state": st,
                    "payload": val,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        conn.query_row(
            "SELECT task_id, owner_team, status, restarts, restart_limit,
                    wait_policy, wait_signals_json, wait_until_ms, last_wake_kind, updated_ms
             FROM durable_tasks WHERE task_id = ?1",
            params![task_id],
            |r| {
                let sig_s: String = r.get(6)?;
                let until_i: Option<i64> = r.get(7)?;
                let upd_i: i64 = r.get(9)?;
                Ok(DurableTaskRecord {
                    task_id: r.get(0)?,
                    owner_team: r.get(1)?,
                    status: r.get(2)?,
                    restarts: r.get(3)?,
                    restart_limit: r.get(4)?,
                    wait_policy: r.get(5)?,
                    wait_signals: serde_json::from_str(&sig_s).unwrap_or_default(),
                    wait_until_ms: until_i.and_then(|v| u64::try_from(v).ok()),
                    last_wake_kind: r.get(8)?,
                    signalled_payloads: payloads.clone(),
                    updated_ms: u64::try_from(upd_i).unwrap_or(0),
                })
            },
        )
        .optional()?
        .ok_or_else(|| TeamLoomError::NotFound(format!("durable task '{task_id}' not found")))
    }

    fn load_symphony_issue_tx(
        conn: &Connection,
        issue_id: &str,
    ) -> Result<SymphonyWorkItem, TeamLoomError> {
        let raw: Option<String> = conn
            .query_row(
                "SELECT item_json FROM symphony_issues WHERE issue_id = ?1",
                params![issue_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(j) = raw else {
            return Err(TeamLoomError::NotFound(format!(
                "symphony issue '{issue_id}' not found"
            )));
        };
        serde_json::from_str(&j).map_err(|e| TeamLoomError::Storage(e.to_string()))
    }

    fn load_all_symphony_issues_tx(
        conn: &Connection,
    ) -> Result<Vec<SymphonyWorkItem>, TeamLoomError> {
        let mut stmt =
            conn.prepare("SELECT item_json FROM symphony_issues ORDER BY issue_id ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.map(|row| {
            serde_json::from_str(&row?).map_err(|e| TeamLoomError::Storage(e.to_string()))
        })
        .collect()
    }
}

struct LoadedCircuit {
    formal: CircuitState,
    record: PrCircuitRecord,
}

/// Parse an actor role identifier string.
pub fn parse_actor_role(raw: &str) -> Result<ActorRole, TeamLoomError> {
    match raw {
        "pm-header" => Ok(ActorRole::PmHeader),
        "pm-pair" => Ok(ActorRole::PmPair),
        "operator" => Ok(ActorRole::Operator),
        "builder" => Ok(ActorRole::Builder),
        "pr-verifier" => Ok(ActorRole::PrVerifier),
        "delivery-reviewer" => Ok(ActorRole::DeliveryReviewer),
        "tester" => Ok(ActorRole::Tester),
        "env-ops" => Ok(ActorRole::EnvOps),
        "historical-pm" => Ok(ActorRole::HistoricalPm),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown actor role '{other}'"
        ))),
    }
}

/// Format an `ActorRole` to canonical kebab-case.
pub fn format_actor_role(role: ActorRole) -> &'static str {
    match role {
        ActorRole::PmHeader => "pm-header",
        ActorRole::PmPair => "pm-pair",
        ActorRole::Operator => "operator",
        ActorRole::Builder => "builder",
        ActorRole::PrVerifier => "pr-verifier",
        ActorRole::DeliveryReviewer => "delivery-reviewer",
        ActorRole::Tester => "tester",
        ActorRole::EnvOps => "env-ops",
        ActorRole::HistoricalPm => "historical-pm",
    }
}

fn parse_seat_state(raw: &str) -> Result<SeatState, TeamLoomError> {
    match raw {
        "active" => Ok(SeatState::Active),
        "idle" => Ok(SeatState::Idle),
        "working" => Ok(SeatState::Working),
        "paused" => Ok(SeatState::Paused),
        "quota_cooldown" => Ok(SeatState::QuotaCooldown),
        "offline" => Ok(SeatState::Offline),
        "retired" => Ok(SeatState::Retired),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown seat state '{other}'"
        ))),
    }
}

fn format_seat_state(st: SeatState) -> &'static str {
    match st {
        SeatState::Active => "active",
        SeatState::Idle => "idle",
        SeatState::Working => "working",
        SeatState::Paused => "paused",
        SeatState::QuotaCooldown => "quota_cooldown",
        SeatState::Offline => "offline",
        SeatState::Retired => "retired",
    }
}

fn parse_optional_quota_timestamp(raw: Option<&str>) -> (Option<u64>, bool) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, false);
    };
    if let Ok(ms) = s.parse::<u64>() {
        return (Some(ms), false);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        if let Ok(ms) = u64::try_from(dt.timestamp_millis()) {
            return (Some(ms), false);
        }
    }
    (None, true)
}

fn parse_a2a_kind(raw: &str) -> Result<A2aMessageKind, TeamLoomError> {
    match raw {
        "dispatch" => Ok(A2aMessageKind::Dispatch),
        "question" => Ok(A2aMessageKind::Question),
        "critique" => Ok(A2aMessageKind::Critique),
        "decision" => Ok(A2aMessageKind::Decision),
        "result" | "review_verdict" => Ok(A2aMessageKind::Result),
        "progress" => Ok(A2aMessageKind::Progress),
        "ack" => Ok(A2aMessageKind::Ack),
        "handoff" => Ok(A2aMessageKind::Handoff),
        "ratify" => Ok(A2aMessageKind::Decision),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown A2A message kind '{other}'"
        ))),
    }
}

fn format_a2a_kind(kind: A2aMessageKind) -> &'static str {
    match kind {
        A2aMessageKind::Dispatch => "dispatch",
        A2aMessageKind::Question => "question",
        A2aMessageKind::Critique => "critique",
        A2aMessageKind::Decision => "decision",
        A2aMessageKind::Result => "result",
        A2aMessageKind::Progress => "progress",
        A2aMessageKind::Ack => "ack",
        A2aMessageKind::Handoff => "handoff",
    }
}

fn parse_message_status(raw: &str) -> MessageStatus {
    match raw {
        "delivered" => MessageStatus::Delivered,
        "acked" => MessageStatus::Acked,
        _ => MessageStatus::Queued,
    }
}

fn parse_ci_state(raw: &str) -> Result<CiState, TeamLoomError> {
    match raw {
        "pending" => Ok(CiState::Pending),
        "success" => Ok(CiState::Success),
        "failure" => Ok(CiState::Failure),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown CI state '{other}'"
        ))),
    }
}

fn format_ci_state(st: CiState) -> &'static str {
    match st {
        CiState::Pending => "pending",
        CiState::Success => "success",
        CiState::Failure => "failure",
    }
}

fn parse_gate_verdict(raw: &str) -> Result<GateVerdict, TeamLoomError> {
    match raw {
        "pending" => Ok(GateVerdict::Pending),
        "pass" => Ok(GateVerdict::Pass),
        "hold" => Ok(GateVerdict::Hold),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown gate verdict '{other}'"
        ))),
    }
}

fn format_gate_verdict(v: GateVerdict) -> &'static str {
    match v {
        GateVerdict::Pending => "pending",
        GateVerdict::Pass => "pass",
        GateVerdict::Hold => "hold",
    }
}

fn parse_circuit_status(raw: &str) -> CircuitStatus {
    match raw {
        "remediating" => CircuitStatus::Remediating,
        "tripped_gate_loop" => CircuitStatus::TrippedGateLoop,
        "merged" => CircuitStatus::Merged,
        "abandoned" => CircuitStatus::Abandoned,
        _ => CircuitStatus::Open,
    }
}

fn format_circuit_status(st: CircuitStatus) -> &'static str {
    match st {
        CircuitStatus::Open => "open",
        CircuitStatus::Remediating => "remediating",
        CircuitStatus::TrippedGateLoop => "tripped_gate_loop",
        CircuitStatus::Merged => "merged",
        CircuitStatus::Abandoned => "abandoned",
    }
}

fn parse_merge_conformity(raw: &str) -> Option<MergeConformity> {
    match raw {
        "conforming" => Some(MergeConformity::Conforming),
        "out_of_band" => Some(MergeConformity::OutOfBand),
        _ => None,
    }
}

fn format_merge_conformity(c: MergeConformity) -> &'static str {
    match c {
        MergeConformity::Conforming => "conforming",
        MergeConformity::OutOfBand => "out_of_band",
    }
}

fn parse_teamwork_run_state(raw: &str) -> Result<TeamworkRunState, TeamLoomError> {
    match raw {
        "planned" => Ok(TeamworkRunState::Planned),
        "running" => Ok(TeamworkRunState::Running),
        "verifying" => Ok(TeamworkRunState::Verifying),
        "completed" => Ok(TeamworkRunState::Completed),
        "halted" => Ok(TeamworkRunState::Halted),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown teamwork run state '{other}'"
        ))),
    }
}

fn format_teamwork_run_state(st: TeamworkRunState) -> &'static str {
    match st {
        TeamworkRunState::Planned => "planned",
        TeamworkRunState::Running => "running",
        TeamworkRunState::Verifying => "verifying",
        TeamworkRunState::Completed => "completed",
        TeamworkRunState::Halted => "halted",
    }
}

fn parse_durable_status(raw: &str) -> Result<DurableStatus, TeamLoomError> {
    match raw {
        "runnable" => Ok(DurableStatus::Runnable),
        "running" => Ok(DurableStatus::Running),
        "sleeping" => Ok(DurableStatus::Sleeping),
        "terminal" => Ok(DurableStatus::Terminal),
        "faulted" => Ok(DurableStatus::Faulted),
        "aborted" => Ok(DurableStatus::Aborted),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown durable status '{other}'"
        ))),
    }
}

fn format_durable_status(st: DurableStatus) -> &'static str {
    match st {
        DurableStatus::Runnable => "runnable",
        DurableStatus::Running => "running",
        DurableStatus::Sleeping => "sleeping",
        DurableStatus::Terminal => "terminal",
        DurableStatus::Faulted => "faulted",
        DurableStatus::Aborted => "aborted",
    }
}

fn parse_slot_state(raw: &str) -> SignalSlotState {
    match raw {
        "available" => SignalSlotState::Available,
        "consumed" => SignalSlotState::Consumed,
        "expired" => SignalSlotState::Expired,
        _ => SignalSlotState::Absent,
    }
}

fn format_slot_state(st: SignalSlotState) -> &'static str {
    match st {
        SignalSlotState::Absent => "absent",
        SignalSlotState::Available => "available",
        SignalSlotState::Consumed => "consumed",
        SignalSlotState::Expired => "expired",
    }
}

fn format_wait_policy(p: WaitPolicy) -> &'static str {
    match p {
        WaitPolicy::Any => "any",
        WaitPolicy::All => "all",
    }
}

fn format_wake_kind(w: WakeKind) -> &'static str {
    match w {
        WakeKind::StillSleeping => "still_sleeping",
        WakeKind::EarlySignal => "early_signal",
        WakeKind::LiveSignal => "live_signal",
        WakeKind::DeadlineExpired => "deadline_expired",
    }
}

fn format_symphony_phase(p: SymphonyPhase) -> &'static str {
    match p {
        SymphonyPhase::Prepare => "prepare",
        SymphonyPhase::Join => "join",
        SymphonyPhase::Review => "review",
        SymphonyPhase::Ci => "ci",
        SymphonyPhase::Merge => "merge",
        SymphonyPhase::Lab => "lab",
        SymphonyPhase::Accept => "accept",
    }
}
