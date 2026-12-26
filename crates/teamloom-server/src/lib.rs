//! Authenticated Axum HTTP control plane and read-only Web Kanban & Swarm Cockpit (`/board`).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use teamloom_core::sdk::{pm_scrum, DynamicTeamworkPlan};
use teamloom_core::store::{
    now_epoch_ms, parse_actor_role, AuthenticatedCaller, SendA2aRequest, TeamLoomStore,
};
use teamloom_core::TeamLoomError;
use teamloom_formal::durable::WaitPolicy;
use teamloom_formal::symphony::CapacityCeilings;
use teamloom_symphony::{KanbanCard, SymphonyPoolSpec, SymphonyWorkItem};

/// Shared HTTP server state.
#[derive(Clone)]
pub struct AppState {
    /// Underlying SQLite WAL + shared workspace store.
    pub store: Arc<TeamLoomStore>,
}

/// Build the complete `axum::Router` for `teamloom-server`.
pub fn build_router(store: Arc<TeamLoomStore>) -> Router {
    let state = AppState { store };
    Router::new()
        .route("/health", get(handle_health))
        .route("/board", get(handle_board_html))
        .route("/api/board/pair", post(handle_board_pair))
        .route("/api/board/approve", post(handle_board_approve))
        .route("/api/board/state", get(handle_board_state))
        .route("/api/status", get(handle_status))
        .route("/api/retro", get(handle_retro))
        .route("/api/events", get(handle_events))
        .route(
            "/api/workspace/check-cleanable",
            post(handle_check_cleanable),
        )
        .route(
            "/api/swarm/seats",
            get(handle_list_seats).post(handle_upsert_seat),
        )
        .route("/api/swarm/handoff", post(handle_handoff))
        .route("/api/a2a/send", post(handle_a2a_send))
        .route("/api/a2a/inbox", get(handle_a2a_inbox))
        .route("/api/a2a/ack", post(handle_a2a_ack))
        .route(
            "/api/workspace/artifacts",
            get(handle_artifact_get).post(handle_artifact_put),
        )
        .route(
            "/api/scrum/circuits",
            get(handle_list_circuits).post(handle_register_circuit),
        )
        .route("/api/scrum/sync-head", post(handle_sync_head))
        .route("/api/scrum/ci", post(handle_record_ci))
        .route("/api/scrum/review", post(handle_record_review))
        .route("/api/scrum/judge-grant", post(handle_judge_grant))
        .route(
            "/api/scrum/judge-accept-residuals",
            post(handle_judge_accept_residuals),
        )
        .route("/api/scrum/merge-permit", post(handle_merge_permit))
        .route("/api/scrum/observe-merge", post(handle_observe_merge))
        .route("/api/scrum/abandon", post(handle_abandon))
        .route("/api/scrum/cycle", post(handle_scrum_cycle))
        .route(
            "/api/scrum/laws",
            get(handle_list_laws).post(handle_ratify_law),
        )
        .route("/api/durable/tasks", post(handle_create_durable))
        .route("/api/durable/park", post(handle_park_durable))
        .route("/api/durable/signal", post(handle_signal_durable))
        .route("/api/durable/restart", post(handle_restart_durable))
        .route(
            "/api/durable/dynamic-teamwork",
            post(handle_dynamic_teamwork),
        )
        .route("/api/kanban/sprints", get(handle_list_kanban))
        .route("/api/kanban/apply", post(handle_apply_kanban))
        .route("/api/symphony/pools", post(handle_upsert_pool))
        .route("/api/symphony/issues", post(handle_upsert_issue))
        .route("/api/symphony/claim", post(handle_claim_issue))
        .route("/api/symphony/complete-phase", post(handle_complete_phase))
        .route("/api/symphony/sweep-timeouts", post(handle_sweep_timeouts))
        .route("/api/symphony/recover", post(handle_recover_issue))
        .route("/api/symphony/accept", post(handle_accept_issue))
        .route("/api/symphony/invalidate", post(handle_invalidate_issue))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(state)
}

/// Bind `addr` and serve `teamloom-server` until SIGINT/cancellation.
pub async fn serve(addr: SocketAddr, store: Arc<TeamLoomStore>) -> Result<(), TeamLoomError> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, build_router(store))
        .await
        .map_err(TeamLoomError::from)
}

struct ApiError(TeamLoomError);

impl From<TeamLoomError> for ApiError {
    fn from(err: TeamLoomError) -> Self {
        Self(err)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = StatusCode::from_u16(self.0.http_status_code())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = serde_json::json!({
            "ok": false,
            "error": self.0.to_string(),
            "http_status": code.as_u16(),
        });
        (code, Json(body)).into_response()
    }
}

fn require_bearer(state: &AppState, headers: &HeaderMap) -> Result<AuthenticatedCaller, ApiError> {
    let Some(raw) = headers.get(header::AUTHORIZATION) else {
        return Err(TeamLoomError::Unauthorized("missing Authorization header".to_string()).into());
    };
    let Ok(val) = raw.to_str() else {
        return Err(
            TeamLoomError::Unauthorized("malformed Authorization header".to_string()).into(),
        );
    };
    let Some(tok) = val.strip_prefix("Bearer ") else {
        return Err(TeamLoomError::Unauthorized("expected Bearer token".to_string()).into());
    };
    Ok(state.store.authenticate_token(tok.trim())?)
}

fn require_operator(caller: &AuthenticatedCaller, action: &str) -> Result<(), ApiError> {
    if !caller.is_operator {
        return Err(TeamLoomError::Forbidden(format!(
            "only operator credential may perform '{action}'"
        ))
        .into());
    }
    Ok(())
}

fn require_pm_or_operator(caller: &AuthenticatedCaller, action: &str) -> Result<(), ApiError> {
    if !caller.is_operator
        && !matches!(
            caller.bound_role,
            Some(
                teamloom_formal::circuit::ActorRole::PmHeader
                    | teamloom_formal::circuit::ActorRole::PmPair
            )
        )
    {
        return Err(TeamLoomError::Forbidden(format!(
            "only operator, pm-header, or pm-pair may perform '{action}'"
        ))
        .into());
    }
    Ok(())
}

fn enforce_actor_matches_caller(
    state: &AppState,
    caller: &AuthenticatedCaller,
    claimed_team: Option<&str>,
) -> Result<(), ApiError> {
    if caller.is_operator {
        return Ok(());
    }
    let Some(claimed) = claimed_team else {
        return Err(TeamLoomError::Forbidden(
            "seat credential cannot omit acting team or act as operator".to_string(),
        )
        .into());
    };
    if caller.bound_team_name.as_deref() != Some(claimed) {
        return Err(TeamLoomError::Forbidden(format!(
            "seat credential for '{:?}' cannot impersonate '{claimed}'",
            caller.bound_team_name
        ))
        .into());
    }
    if let (Some(num), Some(role)) = (caller.bound_team_num, caller.bound_role) {
        state.store.verify_caller_claims(caller, num, role)?;
    }
    Ok(())
}

async fn handle_health() -> impl IntoResponse {
    Json(serde_json::json!({ "ok": true }))
}

#[derive(Deserialize)]
struct CleanupCheck {
    resource: String,
}

async fn handle_check_cleanable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CleanupCheck>,
) -> Result<impl IntoResponse, ApiError> {
    require_bearer(&state, &headers)?;
    state.store.check_cleanable(&req.resource)?;
    Ok(Json(serde_json::json!({"cleanable": true})))
}

async fn handle_retro(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    require_bearer(&state, &headers)?;
    Ok(Json(state.store.status_snapshot(now_epoch_ms())?.retro))
}

async fn handle_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let snap = state.store.status_snapshot(now_epoch_ms())?;
    Ok(Json(snap))
}

#[derive(Deserialize)]
struct EventsQuery {
    since: Option<u64>,
    limit: Option<usize>,
}

async fn handle_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let events = state
        .store
        .list_audit_events(q.since.unwrap_or(0), q.limit.unwrap_or(100))?;
    Ok(Json(serde_json::json!({ "events": events })))
}

#[derive(Deserialize)]
struct UpsertSeatReq {
    team_name: String,
    role: String,
    host: String,
    client: String,
    session_id: Option<String>,
    pane_id: Option<String>,
    worktree: Option<String>,
    state: Option<String>,
    quota_until: Option<String>,
    epoch: Option<u64>,
    seat_token: Option<String>,
}

async fn handle_upsert_seat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<UpsertSeatReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    if !caller.is_operator {
        if caller.bound_team_name.as_deref() != Some(req.team_name.as_str()) {
            return Err(TeamLoomError::Forbidden(
                "only operator may create seats or modify another seat".to_string(),
            )
            .into());
        }
        if req.seat_token.is_some() {
            return Err(TeamLoomError::Forbidden(
                "only operator may assign or rotate seat credentials".to_string(),
            )
            .into());
        }
        let requested_role = parse_actor_role(&req.role)?;
        if Some(requested_role) != caller.bound_role {
            return Err(TeamLoomError::Forbidden(
                "seat cannot modify its own assigned role".to_string(),
            )
            .into());
        }
    }
    let now = now_epoch_ms();
    let effective_state = match req.state.as_deref() {
        Some(s) => s.to_string(),
        None => state
            .store
            .list_seats(0)?
            .into_iter()
            .find(|s| s.team_name == req.team_name)
            .map(|s| s.state)
            .unwrap_or_else(|| "active".to_string()),
    };
    let rec = state.store.upsert_seat(
        &req.team_name,
        &req.role,
        &req.host,
        &req.client,
        req.session_id.as_deref(),
        req.pane_id.as_deref(),
        req.worktree.as_deref(),
        &effective_state,
        req.quota_until.as_deref(),
        req.epoch,
        req.seat_token.as_deref(),
        now,
    )?;
    Ok(Json(rec))
}

async fn handle_list_seats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let seats = state.store.list_seats(now_epoch_ms())?;
    Ok(Json(serde_json::json!({ "teams": seats })))
}

#[derive(Deserialize)]
struct HandoffReq {
    role: String,
    initiator_team: Option<String>,
    from_team: String,
    to_team: String,
}

async fn handle_handoff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<HandoffReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.initiator_team.as_deref())?;
    let is_header = match req.role.as_str() {
        "pm-header" => true,
        "pm-pair" => false,
        other => {
            return Err(TeamLoomError::InvalidInput(format!(
                "handoff role must be pm-header or pm-pair, got '{other}'"
            ))
            .into());
        }
    };
    let epoch = state.store.handoff_pm_role(
        is_header,
        req.initiator_team.as_deref(),
        caller.is_operator,
        &req.from_team,
        &req.to_team,
        now_epoch_ms(),
    )?;
    Ok(Json(
        serde_json::json!({ "ok": true, "new_leader_epoch": epoch }),
    ))
}

async fn handle_a2a_send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SendA2aRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.from_team))?;
    let now = now_epoch_ms();
    let rec = state.store.send_a2a(req, now)?;
    if rec.wake_pending && rec.target_kind == "team" {
        let store_bg = state.store.clone();
        let target_team = rec.target_value.clone();
        let sender_team = rec.from_team.clone();
        let msg_id = rec.msg_id.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(seats) = store_bg.list_seats(now) {
                if let Some(seat) = seats.into_iter().find(|s| s.team_name == target_team) {
                    if let Some(pane) = seat.pane_id {
                        let transport = if matches!(seat.host.as_str(), "localhost" | "127.0.0.1") {
                            teamloom_core::runtime::HostTransport::Local
                        } else {
                            teamloom_core::runtime::HostTransport::Ssh { target: seat.host }
                        };
                        let ctrl = teamloom_core::runtime::RuntimeController;
                        let delivered = ctrl
                            .inject_wake_notice(
                                &transport,
                                teamloom_core::runtime::MultiplexerKind::Tern,
                                &pane,
                                &target_team,
                                &sender_team,
                                &msg_id,
                            )
                            .unwrap_or(false)
                            || ctrl
                                .inject_wake_notice(
                                    &transport,
                                    teamloom_core::runtime::MultiplexerKind::Tmux,
                                    &pane,
                                    &target_team,
                                    &sender_team,
                                    &msg_id,
                                )
                                .unwrap_or(false);
                        let _ = store_bg.record_wake_attempt(&msg_id, delivered);
                    }
                }
            }
        });
    }
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct InboxQuery {
    team: String,
    unread: Option<bool>,
    lease_ms: Option<u64>,
    limit: Option<usize>,
}

async fn handle_a2a_inbox(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<InboxQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    let is_own_inbox = caller.bound_team_name.as_deref() == Some(q.team.as_str());
    if !is_own_inbox
        && !caller.is_operator
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmHeader)
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmPair)
    {
        enforce_actor_matches_caller(&state, &caller, Some(&q.team))?;
    }
    let effective_lease = if is_own_inbox { q.lease_ms } else { None };
    let msgs = state.store.pull_inbox(
        &q.team,
        q.unread.unwrap_or(false),
        effective_lease,
        q.limit.unwrap_or(50),
        now_epoch_ms(),
    )?;
    Ok(Json(
        serde_json::json!({ "team": q.team, "messages": msgs }),
    ))
}

#[derive(Deserialize)]
struct AckReq {
    msg_id: String,
    actor_team: String,
}

async fn handle_a2a_ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AckReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.actor_team))?;
    let rec = state
        .store
        .ack_a2a(&req.msg_id, &req.actor_team, now_epoch_ms())?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct ArtifactPutReq {
    rel_path: String,
    content_utf8: String,
}

async fn handle_artifact_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ArtifactPutReq>,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let att = state
        .store
        .put_shared_artifact(&req.rel_path, req.content_utf8.as_bytes())?;
    Ok(Json(att))
}

#[derive(Deserialize)]
struct ArtifactGetQuery {
    rel_path: String,
    expected_sha256: Option<String>,
}

async fn handle_artifact_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ArtifactGetQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let bytes = state
        .store
        .get_shared_artifact(&q.rel_path, q.expected_sha256.as_deref())?;
    Ok(Json(serde_json::json!({
        "rel_path": q.rel_path,
        "content_utf8": String::from_utf8_lossy(&bytes),
    })))
}

#[derive(Deserialize)]
struct RegisterCircuitReq {
    pr_number: u32,
    caller_team: Option<String>,
    owner_team: String,
    head_sha: String,
    base_sha: String,
    diff_text: String,
    initial_objections: Option<u32>,
    default_max_objections: Option<u32>,
    requested_max_objections: Option<u32>,
    max_judge_grants: Option<u32>,
}

async fn handle_register_circuit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterCircuitReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.caller_team.as_deref())?;
    if !caller.is_operator
        && (req.default_max_objections.is_some()
            || req.max_judge_grants.is_some()
            || req.initial_objections.unwrap_or(0) > 0)
    {
        return Err(TeamLoomError::Forbidden(
            "non-operator caller cannot override default circuit objection or judge grant limits"
                .to_string(),
        )
        .into());
    }
    let def_max_obj = req.default_max_objections.unwrap_or(2);
    let max_grants = req.max_judge_grants.unwrap_or(2);
    if def_max_obj > 10 || max_grants > 10 || req.requested_max_objections.unwrap_or(0) > 10 {
        return Err(TeamLoomError::InvalidInput(
            "circuit objection and judge grant ceilings cannot exceed 10".to_string(),
        )
        .into());
    }
    let rec = state.store.register_pr_circuit(
        req.pr_number,
        req.caller_team.as_deref(),
        caller.is_operator,
        &req.owner_team,
        &req.head_sha,
        &req.base_sha,
        req.diff_text.as_bytes(),
        req.initial_objections.unwrap_or(0),
        def_max_obj,
        req.requested_max_objections,
        max_grants,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

async fn handle_list_circuits(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let list = state.store.list_pr_circuits()?;
    Ok(Json(serde_json::json!({ "circuits": list })))
}

#[derive(Deserialize)]
struct SyncHeadReq {
    pr_number: u32,
    new_head_sha: String,
    new_base_sha: String,
    diff_text: String,
}

async fn handle_sync_head(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SyncHeadReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_operator(&caller, "sync-head")?;
    let rec = state.store.sync_pr_head(
        req.pr_number,
        &req.new_head_sha,
        &req.new_base_sha,
        req.diff_text.as_bytes(),
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct RecordCiReq {
    pr_number: u32,
    target_head_sha: String,
    ci_state: String,
}

async fn handle_record_ci(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RecordCiReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_operator(&caller, "record-ci")?;
    let rec = state.store.record_pr_ci(
        req.pr_number,
        &req.target_head_sha,
        &req.ci_state,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct RecordReviewReq {
    pr_number: u32,
    is_delivery_gate: bool,
    reviewer_team: String,
    target_patch_hash: String,
    verdict: String,
}

async fn handle_record_review(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RecordReviewReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.reviewer_team))?;
    let rec = state.store.record_pr_review(
        req.pr_number,
        req.is_delivery_gate,
        &req.reviewer_team,
        &req.target_patch_hash,
        &req.verdict,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct JudgeGrantReq {
    pr_number: u32,
    caller_team: Option<String>,
    rationale_en: String,
}

async fn handle_judge_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JudgeGrantReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.caller_team.as_deref())?;
    let rec = state.store.judge_grant_next_round(
        req.pr_number,
        req.caller_team.as_deref(),
        caller.is_operator,
        &req.rationale_en,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct JudgeResidualsReq {
    pr_number: u32,
    caller_team: Option<String>,
    target_patch_hash: String,
    rationale_en: String,
}

async fn handle_judge_accept_residuals(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<JudgeResidualsReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.caller_team.as_deref())?;
    let rec = state.store.judge_accept_residuals(
        req.pr_number,
        req.caller_team.as_deref(),
        caller.is_operator,
        &req.target_patch_hash,
        &req.rationale_en,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct MergePermitReq {
    pr_number: u32,
    requester_team: Option<String>,
}

async fn handle_merge_permit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MergePermitReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.requester_team.as_deref())?;
    let rec = state.store.request_merge_permit(
        req.pr_number,
        req.requester_team.as_deref(),
        caller.is_operator,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct ObserveMergeReq {
    pr_number: u32,
    merged_head_sha: String,
    merge_commit_sha: String,
}

async fn handle_observe_merge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ObserveMergeReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_operator(&caller, "observe-merge")?;
    let rec = state.store.observe_pr_merge(
        req.pr_number,
        &req.merged_head_sha,
        &req.merge_commit_sha,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct AbandonReq {
    pr_number: u32,
    caller_team: Option<String>,
    rationale_en: String,
}

async fn handle_abandon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AbandonReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, req.caller_team.as_deref())?;
    let rec = state.store.abandon_pr_circuit(
        req.pr_number,
        req.caller_team.as_deref(),
        caller.is_operator,
        &req.rationale_en,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct ScrumCycleReq {
    scope: String,
    pm_header: String,
}

async fn handle_scrum_cycle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ScrumCycleReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.pm_header))?;
    let rep = pm_scrum(&state.store, &req.scope, &req.pm_header, now_epoch_ms())?;
    Ok(Json(rep))
}

async fn handle_list_laws(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let laws = state.store.list_laws()?;
    Ok(Json(serde_json::json!({ "laws": laws })))
}

#[derive(Deserialize)]
struct RatifyLawReq {
    law_id: String,
    version: u32,
    title: String,
    body_en: String,
    header_team: String,
    pair_team: String,
}

async fn handle_ratify_law(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RatifyLawReq>,
) -> Result<Response, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    let Some(caller_team) = caller.bound_team_name.as_deref() else {
        return Err(TeamLoomError::Forbidden(
            "constitutional laws require two-seat consent from active pm-header and pm-pair seats"
                .to_string(),
        )
        .into());
    };
    let (ratified_now, rec) = state.store.submit_law_consent(
        caller_team,
        &req.law_id,
        req.version,
        &req.title,
        &req.body_en,
        &req.header_team,
        &req.pair_team,
        now_epoch_ms(),
    )?;
    if ratified_now {
        Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ratified",
                "law": rec,
            })),
        )
            .into_response())
    } else {
        Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "status": "pending_peer_consent",
                "law_id": req.law_id,
                "version": req.version,
                "consented_by": caller_team,
            })),
        )
            .into_response())
    }
}

#[derive(Deserialize)]
struct CreateDurableReq {
    task_id: String,
    owner_team: String,
    restart_limit: Option<u32>,
}

async fn handle_create_durable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateDurableReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.owner_team))?;
    let rec = state.store.create_durable_task(
        &req.task_id,
        &req.owner_team,
        req.restart_limit.unwrap_or(3),
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct ParkDurableReq {
    task_id: String,
    policy: String,
    wait_signals: Vec<(String, String)>,
    until_ms: Option<u64>,
}

async fn handle_park_durable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ParkDurableReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    let existing = state.store.get_durable_task(&req.task_id)?;
    enforce_actor_matches_caller(&state, &caller, Some(&existing.owner_team))?;
    let pol = if req.policy.eq_ignore_ascii_case("all") {
        WaitPolicy::All
    } else {
        WaitPolicy::Any
    };
    let rec = state.store.park_durable_task(
        &req.task_id,
        pol,
        req.wait_signals,
        req.until_ms,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
}

#[derive(Deserialize)]
struct SignalDurableReq {
    task_id: String,
    signal_name: String,
    signal_key: String,
    payload: serde_json::Value,
}

async fn handle_signal_durable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SignalDurableReq>,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let (outcome, task) = state.store.deliver_durable_signal(
        &req.task_id,
        &req.signal_name,
        &req.signal_key,
        &req.payload,
        now_epoch_ms(),
    )?;
    Ok(Json(serde_json::json!({
        "outcome": format!("{outcome:?}"),
        "payload": req.payload,
        "task": task,
    })))
}

#[derive(Deserialize)]
struct RestartDurableReq {
    task_id: String,
}

async fn handle_restart_durable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RestartDurableReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    let existing = state.store.get_durable_task(&req.task_id)?;
    enforce_actor_matches_caller(&state, &caller, Some(&existing.owner_team))?;
    let rec = state
        .store
        .record_durable_restart(&req.task_id, now_epoch_ms())?;
    Ok(Json(rec))
}

async fn handle_dynamic_teamwork(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(plan): Json<DynamicTeamworkPlan>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&plan.pm_header_team))?;
    let (msgs, task) = teamloom_core::sdk::dynamic_teamwork(&state.store, &plan, now_epoch_ms())?;
    Ok(Json(serde_json::json!({
        "dispatched_msg_ids": msgs,
        "parked_task": task,
    })))
}

async fn handle_list_kanban(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let list = state.store.list_kanban_sprints()?;
    Ok(Json(serde_json::json!({ "sprints": list })))
}

#[derive(Deserialize)]
struct ApplyKanbanReq {
    scope: String,
    expected_version: Option<u64>,
    cards: Vec<KanbanCard>,
    actor: String,
}

async fn handle_apply_kanban(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ApplyKanbanReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.actor))?;
    let is_pm_or_op = caller.is_operator
        || matches!(
            caller.bound_role,
            Some(
                teamloom_formal::circuit::ActorRole::PmHeader
                    | teamloom_formal::circuit::ActorRole::PmPair
            )
        );
    if !is_pm_or_op {
        let existing_sprints = state.store.list_kanban_sprints()?;
        let prev_sprint = existing_sprints.iter().find(|s| s.scope == req.scope);
        for card in &req.cards {
            let prev_owner = prev_sprint
                .and_then(|s| s.cards.get(&card.card_id))
                .and_then(|c| c.owner_team.as_deref());
            let new_owner = card.owner_team.as_deref().or(prev_owner);
            if new_owner != caller.bound_team_name.as_deref()
                || (prev_owner.is_some() && prev_owner != caller.bound_team_name.as_deref())
            {
                return Err(TeamLoomError::Forbidden(
                    "non-PM seat may only update Kanban cards owned by its own team".to_string(),
                )
                .into());
            }
        }
    }
    let res = state.store.apply_kanban_sprint(
        &req.scope,
        req.expected_version,
        req.cards,
        &req.actor,
        now_epoch_ms(),
    )?;
    Ok(Json(res))
}

async fn handle_upsert_pool(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SymphonyPoolSpec>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_operator(&caller, "upsert-symphony-pool")?;
    state.store.upsert_symphony_pool(&req)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn handle_upsert_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SymphonyWorkItem>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_operator(&caller, "upsert-symphony-issue")?;
    state.store.upsert_symphony_issue(&req, now_epoch_ms())?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ClaimIssueReq {
    issue_id: String,
    holder_team: String,
    lease_ms: Option<u64>,
}

async fn handle_claim_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ClaimIssueReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.holder_team))?;
    let ceilings = CapacityCeilings {
        active_per_pool: 4,
        active_all: 12,
        open_trees: 16,
        final_check_wip: 4,
        merge_queues: 1,
        lab_slots: 2,
    };
    let (item, phase) = state.store.claim_symphony_issue(
        &req.issue_id,
        &req.holder_team,
        ceilings,
        req.lease_ms.unwrap_or(1_800_000),
        now_epoch_ms(),
    )?;
    Ok(Json(serde_json::json!({
        "item": item,
        "effective_phase": format!("{phase:?}"),
    })))
}

#[derive(Deserialize)]
struct CompletePhaseReq {
    issue_id: String,
    expected_version: u64,
    elapsed_ms: Option<u64>,
}

async fn handle_complete_phase(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CompletePhaseReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    let existing = state.store.get_symphony_issue(&req.issue_id)?;
    enforce_actor_matches_caller(&state, &caller, existing.holder_team.as_deref())?;
    let item = state.store.complete_symphony_phase(
        &req.issue_id,
        req.expected_version,
        req.elapsed_ms.unwrap_or(1_000),
        now_epoch_ms(),
    )?;
    Ok(Json(item))
}

async fn handle_sweep_timeouts(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_pm_or_operator(&caller, "sweep-symphony-timeouts")?;
    let fenced = state.store.sweep_symphony_timeouts(now_epoch_ms())?;
    Ok(Json(serde_json::json!({ "fenced_uncertain": fenced })))
}

#[derive(Deserialize)]
struct RecoverIssueReq {
    issue_id: String,
    expected_version: u64,
    termination_verified: bool,
}

async fn handle_recover_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RecoverIssueReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_pm_or_operator(&caller, "recover-symphony-issue")?;
    let item = state.store.recover_symphony_issue(
        &req.issue_id,
        req.expected_version,
        req.termination_verified,
        now_epoch_ms(),
    )?;
    Ok(Json(item))
}

#[derive(Deserialize)]
struct AcceptIssueReq {
    issue_id: String,
    expected_version: u64,
    reviewer_team: String,
}

async fn handle_accept_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<AcceptIssueReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    enforce_actor_matches_caller(&state, &caller, Some(&req.reviewer_team))?;
    let (item, pts) = state.store.accept_symphony_issue(
        &req.issue_id,
        req.expected_version,
        &req.reviewer_team,
        now_epoch_ms(),
    )?;
    Ok(Json(
        serde_json::json!({ "item": item, "project_points": pts }),
    ))
}

#[derive(Deserialize)]
struct InvalidateIssueReq {
    issue_id: String,
    expected_version: u64,
}

async fn handle_invalidate_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<InvalidateIssueReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    require_pm_or_operator(&caller, "invalidate-symphony-issue")?;
    let (item, pts) = state.store.invalidate_symphony_issue(
        &req.issue_id,
        req.expected_version,
        now_epoch_ms(),
    )?;
    Ok(Json(
        serde_json::json!({ "item": item, "project_points": pts }),
    ))
}

// -----------------------------------------------------------------------------
// 12-Hex Browser-Paired Read-Only Web Kanban & Swarm Cockpit (`/board`)
// -----------------------------------------------------------------------------

async fn handle_board_pair(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let code = state.store.create_board_pairing_code(now_epoch_ms())?;
    Ok(Json(serde_json::json!({
        "code_12hex": code,
        "approve_command": format!("teamloom board approve {code}"),
    })))
}

#[derive(Deserialize, Serialize)]
struct BoardApproveReq {
    code_12hex: String,
}

async fn handle_board_approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<BoardApproveReq>,
) -> Result<impl IntoResponse, ApiError> {
    let caller = require_bearer(&state, &headers)?;
    if !caller.is_operator
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmHeader)
    {
        return Err(TeamLoomError::Forbidden(
            "only operator or pm-header may approve browser board pairing".to_string(),
        )
        .into());
    }
    let session_token = state
        .store
        .approve_board_pairing_code(&req.code_12hex, now_epoch_ms())?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "board_session_token": session_token,
    })))
}

async fn handle_board_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<BTreeMap<String, String>>,
) -> Result<impl IntoResponse, ApiError> {
    let cookie_tok = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|cookies| {
            cookies
                .split(';')
                .map(str::trim)
                .find_map(|kv| kv.strip_prefix("teamloom_board="))
        })
        .map(str::to_string)
        .or_else(|| q.get("session").cloned())
        .unwrap_or_default();

    if !state
        .store
        .verify_board_session(&cookie_tok, now_epoch_ms())?
    {
        return Err(TeamLoomError::Unauthorized(
            "unpaired browser session; approve a 12-hex code with `teamloom board approve <code>`"
                .to_string(),
        )
        .into());
    }
    let mut snap = state.store.status_snapshot(now_epoch_ms())?;
    for seat in &mut snap.teams {
        seat.session_id = None;
        seat.worktree = None;
    }
    for sprint in &mut snap.kanban_sprints {
        for card in sprint.cards.values_mut() {
            card.pinned_resources.clear();
        }
    }
    Ok(Json(snap))
}

async fn handle_board_html() -> Html<&'static str> {
    Html(BOARD_HTML)
}

const BOARD_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>teamloom · Scrum KANBAN & Multi-Host Swarm Cockpit</title>
  <style>
    :root {
      --bg: #0b0f17;
      --panel: #131a26;
      --panel-2: #192231;
      --border: #263349;
      --text: #e6edf3;
      --muted: #8b9bb4;
      --accent: #58a6ff;
      --green: #3fb950;
      --yellow: #d29922;
      --red: #f85149;
      --purple: #a371f7;
      --cyan: #39c5cf;
    }
    * { box-sizing: border-box; }
    body {
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
      background: var(--bg);
      color: var(--text);
      margin: 0;
      padding: 20px 24px 48px;
      line-height: 1.45;
    }
    .mono { font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; }
    header {
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 12px;
      margin-bottom: 18px;
      padding-bottom: 14px;
      border-bottom: 1px solid var(--border);
    }
    .brand { display: flex; align-items: center; gap: 12px; }
    .brand h1 { font-size: 20px; margin: 0; color: var(--text); letter-spacing: -0.2px; }
    .badge {
      display: inline-flex;
      align-items: center;
      padding: 2px 8px;
      border-radius: 999px;
      font-size: 11px;
      font-weight: 600;
      border: 1px solid var(--border);
      background: var(--panel-2);
      color: var(--muted);
    }
    .badge.green { color: var(--green); border-color: rgba(63,185,80,0.4); background: rgba(63,185,80,0.1); }
    .badge.yellow { color: var(--yellow); border-color: rgba(210,153,34,0.4); background: rgba(210,153,34,0.1); }
    .badge.red { color: var(--red); border-color: rgba(248,81,73,0.4); background: rgba(248,81,73,0.1); }
    .badge.blue { color: var(--accent); border-color: rgba(88,166,255,0.4); background: rgba(88,166,255,0.1); }
    .badge.purple { color: var(--purple); border-color: rgba(163,113,247,0.4); background: rgba(163,113,247,0.1); }
    .controls { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
    button, input {
      background: var(--panel-2);
      color: var(--text);
      border: 1px solid var(--border);
      border-radius: 6px;
      padding: 6px 11px;
      font-size: 12px;
    }
    button { cursor: pointer; font-weight: 500; }
    button:hover { border-color: var(--accent); }
    .kpis {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(165px, 1fr));
      gap: 12px;
      margin-bottom: 18px;
    }
    .kpi {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 10px;
      padding: 12px 14px;
    }
    .kpi .label { font-size: 11px; text-transform: uppercase; letter-spacing: 0.5px; color: var(--muted); }
    .kpi .val { font-size: 22px; font-weight: 700; margin-top: 4px; }
    .kpi .sub { font-size: 11px; color: var(--muted); margin-top: 2px; }
    .tabs {
      display: flex;
      gap: 8px;
      flex-wrap: wrap;
      margin-bottom: 14px;
    }
    .tab {
      padding: 6px 12px;
      border-radius: 8px;
      background: var(--panel);
      border: 1px solid var(--border);
      color: var(--muted);
      cursor: pointer;
      font-size: 12px;
      font-weight: 600;
    }
    .tab.active {
      background: rgba(88,166,255,0.15);
      color: var(--accent);
      border-color: var(--accent);
    }
    .kanban-grid {
      display: grid;
      grid-template-columns: repeat(6, minmax(235px, 1fr));
      gap: 12px;
      overflow-x: auto;
      padding-bottom: 8px;
      margin-bottom: 24px;
    }
    .col {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 10px;
      display: flex;
      flex-direction: column;
      min-height: 280px;
    }
    .col-hdr {
      padding: 10px 12px;
      border-bottom: 1px solid var(--border);
      display: flex;
      justify-content: space-between;
      align-items: center;
      font-size: 12px;
      font-weight: 700;
      text-transform: uppercase;
      letter-spacing: 0.4px;
    }
    .col-body { padding: 10px; display: flex; flex-direction: column; gap: 10px; }
    .kcard {
      background: var(--panel-2);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 10px 11px;
      font-size: 12.5px;
    }
    .kcard-top { display: flex; justify-content: space-between; align-items: center; gap: 6px; margin-bottom: 6px; }
    .kcard-id { font-weight: 700; color: var(--accent); font-size: 11.5px; }
    .kcard-title { font-weight: 600; color: var(--text); margin-bottom: 7px; }
    .kcard-meta { display: flex; flex-wrap: wrap; gap: 5px; font-size: 11px; color: var(--muted); }
    .kcard-summary {
      margin-top: 7px;
      padding-top: 6px;
      border-top: 1px dashed var(--border);
      font-size: 11.5px;
      color: #b7c4d6;
    }
    .kcard-blocker {
      margin-top: 7px;
      padding: 5px 7px;
      border-radius: 5px;
      background: rgba(248,81,73,0.12);
      border: 1px solid rgba(248,81,73,0.35);
      color: #ffa198;
      font-size: 11px;
    }
    .section-grid {
      display: grid;
      grid-template-columns: 1fr;
      gap: 18px;
    }
    .panel {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 10px;
      padding: 14px 16px;
      overflow-x: auto;
    }
    .panel h2 { font-size: 14px; margin: 0 0 12px; color: var(--accent); text-transform: uppercase; letter-spacing: 0.4px; }
    table { width: 100%; border-collapse: collapse; font-size: 12px; }
    th, td { text-align: left; padding: 8px 10px; border-bottom: 1px solid var(--border); vertical-align: top; }
    th { color: var(--muted); font-weight: 600; font-size: 11px; text-transform: uppercase; }
    #pair-box { margin-bottom: 16px; display: none; }
  </style>
</head>
<body>
  <header>
    <div class="brand">
      <h1>teamloom · Scrum KANBAN &amp; Multi-Host Swarm Cockpit</h1>
      <span id="conn-badge" class="badge yellow">Connecting...</span>
      <span class="badge purple mono">Verus Verified</span>
    </div>
    <div class="controls">
      <input id="search" placeholder="Filter cards / owner / PR..." oninput="render()" size="24" />
      <button onclick="refresh()">Refresh Now</button>
      <button onclick="togglePair()">Pair Browser</button>
    </div>
  </header>

  <div id="pair-box" class="panel">
    <h2>12-Hex Read-Only Browser Pairing</h2>
    <div class="controls">
      <button onclick="requestCode()">1. Generate 12-Hex Code</button>
      <input id="tok" placeholder="2. Paste approved board_session_token" size="44" class="mono" />
      <button onclick="saveSession()">3. Save Session</button>
      <span id="pair-msg" class="mono" style="font-size:12px;color:var(--cyan);"></span>
    </div>
  </div>

  <div id="kpis" class="kpis"></div>
  <div id="sprint-tabs" class="tabs"></div>
  <div id="kanban" class="kanban-grid"></div>
  <section class="panel" aria-label="Sprint retrospective">
    <h2>Retrospective</h2>
    <div id="retro"></div>
    <details><summary>Review playbook</summary>
      Verify independent approvals on the final patch. After a base sync, keep verdicts only
      for an unchanged patch and rerun CI on the new head. Investigate out-of-band merges.
      The cycle clock runs from registration to the first merge observation.
    </details>
  </section>

  <div class="section-grid">
    <div class="panel">
      <h2>Anti-Trap PR Gate-Loop Circuits &amp; Symphony Pipeline</h2>
      <div id="circuits-table"></div>
    </div>
    <div class="panel">
      <h2>Multi-Host Heterogeneous AI Engineer Daemon Seats</h2>
      <div id="seats-table"></div>
    </div>
    <div class="panel">
      <h2>Bilaterally Ratified Constitutional Laws (PM-Header &amp; PM-Pair)</h2>
      <div id="laws-table"></div>
    </div>
  </div>

  <script>
    let SNAP = null;
    let ACTIVE_SPRINT = 'ALL';
    let SESSION_PARAM = new URLSearchParams(window.location.search).get('session') || '';
    if (SESSION_PARAM) {
      document.cookie = 'teamloom_board=' + encodeURIComponent(SESSION_PARAM) + '; Path=/; SameSite=Lax';
    }

    function esc(s) {
      return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
    }
    function togglePair() {
      const el = document.getElementById('pair-box');
      el.style.display = el.style.display === 'block' ? 'none' : 'block';
    }
    async function requestCode() {
      const r = await fetch('/api/board/pair', { method: 'POST' });
      const d = await r.json();
      document.getElementById('pair-msg').textContent = 'Run: ' + d.approve_command;
    }
    function saveSession() {
      const v = document.getElementById('tok').value.trim();
      if (!v) return;
      SESSION_PARAM = v;
      document.cookie = 'teamloom_board=' + encodeURIComponent(v) + '; Path=/; SameSite=Lax';
      refresh();
    }
    function badgeClass(v) {
      const s = String(v || '').toLowerCase();
      if (['done','pass','success','merged','active','conforming','accepted'].includes(s)) return 'green';
      if (['review','remediating','idle','pending','ci','lab'].includes(s)) return 'yellow';
      if (['blocked','hold','failure','tripped_gate_loop','quota_cooldown','out_of_band','uncertain'].includes(s)) return 'red';
      if (['pm-header','pm-pair'].includes(s)) return 'purple';
      return 'blue';
    }
    async function refresh() {
      try {
        const url = SESSION_PARAM ? ('/api/board/state?session=' + encodeURIComponent(SESSION_PARAM)) : '/api/board/state';
        const r = await fetch(url);
        if (!r.ok) {
          document.getElementById('conn-badge').className = 'badge red';
          document.getElementById('conn-badge').textContent = 'Unpaired (click Pair Browser)';
          document.getElementById('pair-box').style.display = 'block';
          return;
        }
        SNAP = await r.json();
        document.getElementById('conn-badge').className = 'badge green';
        document.getElementById('conn-badge').textContent = 'Live · Epoch ' + SNAP.leader_epoch;
        render();
      } catch (e) {
        document.getElementById('conn-badge').className = 'badge red';
        document.getElementById('conn-badge').textContent = 'Offline';
      }
    }
    function setSprint(sc) { ACTIVE_SPRINT = sc; render(); }

    function render() {
      if (!SNAP) return;
      const q = (document.getElementById('search').value || '').trim().toLowerCase();
      const sprints = SNAP.kanban_sprints || [];
      let allCards = [];
      for (const sp of sprints) {
        const cardsObj = sp.cards || {};
        for (const k of Object.keys(cardsObj)) {
          allCards.push({ ...cardsObj[k], _scope: sp.scope, _ver: sp.version });
        }
      }
      const stats = ACTIVE_SPRINT === 'ALL' ? SNAP.retro?.overall : SNAP.retro?.sprints?.[ACTIVE_SPRINT];
      const rate = (x,n) => n ? Math.round(100*x/n)+'% ('+x+'/'+n+')' : 'no samples';
      document.getElementById('retro').textContent = stats
        ? [stats.timed ? 'Mean cycle '+(stats.total_cycle_ms/stats.timed/60000).toFixed(1)+' min ('+stats.timed+' timed)' : 'No timed merges',
           'Patch retained '+rate(stats.preserved,stats.syncs),
           'Four-eye pass '+rate(stats.four_eye_pass, stats.merged),
           'Conforming '+rate(stats.conforming, stats.merged)].join('   ·   ')
        : 'No linked PR evidence for this sprint.';
      const doneAll = allCards.filter(c => c.state === 'done').length;
      const activeSeats = (SNAP.teams || []).filter(t => t.state === 'active' || t.state === 'idle').length;
      const openCircuits = (SNAP.pr_circuits || []).filter(c => c.status !== 'merged' && c.status !== 'abandoned').length;
      const mergedCircuits = (SNAP.pr_circuits || []).filter(c => c.status === 'merged').length;

      document.getElementById('kpis').innerHTML = [
        { l: 'Kanban Delivery', v: doneAll + ' / ' + allCards.length, s: sprints.length + ' Scrum Sprints' },
        { l: 'PR Gate Circuits', v: openCircuits + ' Open · ' + mergedCircuits + ' Merged', s: (SNAP.pr_circuits || []).length + ' Tracked PRs' },
        { l: 'Multi-Host Swarm', v: activeSeats + ' Ready / ' + (SNAP.teams || []).length, s: 'Mode: ' + SNAP.project_mode },
        { l: 'Duplex A2A Queue', v: SNAP.unread_a2a_messages + ' Unsettled', s: SNAP.total_a2a_messages + ' Total Envelopes' },
        { l: 'Symphony & Laws', v: (SNAP.laws || []).length + ' Laws · ' + SNAP.project_points + ' pts', s: 'Fencing Epoch ' + SNAP.leader_epoch },
      ].map(x => `<div class="kpi"><div class="label">${esc(x.l)}</div><div class="val">${esc(x.v)}</div><div class="sub">${esc(x.s)}</div></div>`).join('');

      let tabsHtml = `<button class="tab ${ACTIVE_SPRINT === 'ALL' ? 'active' : ''}" onclick="setSprint('ALL')">All Sprints (${allCards.length})</button>`;
      for (const sp of sprints) {
        const list = Object.values(sp.cards || {});
        const d = list.filter(c => c.state === 'done').length;
        const label = sp.sprint_name ? `${sp.scope} · ${sp.sprint_name}` : sp.scope;
        tabsHtml += `<button class="tab ${ACTIVE_SPRINT === sp.scope ? 'active' : ''}" onclick="setSprint('${esc(sp.scope)}')">${esc(label)} (${d}/${list.length} · v${sp.version})</button>`;
      }
      document.getElementById('sprint-tabs').innerHTML = tabsHtml;

      const filtered = allCards.filter(c => {
        if (ACTIVE_SPRINT !== 'ALL' && c._scope !== ACTIVE_SPRINT) return false;
        if (!q) return true;
        const hay = `${c.card_id} ${c.title} ${c.owner_team||''} ${c._scope} ${c.pr_number||''} ${c.result_summary||''} ${c.blocker||''}`.toLowerCase();
        return hay.includes(q);
      });

      const cols = [
        { key: 'backlog', title: 'Backlog' },
        { key: 'todo', title: 'Todo' },
        { key: 'active', title: 'In Progress' },
        { key: 'review', title: 'In Review' },
        { key: 'blocked', title: 'Blocked' },
        { key: 'done', title: 'Done' },
      ];
      document.getElementById('kanban').innerHTML = cols.map(col => {
        const items = filtered.filter(c => c.state === col.key);
        const pts = items.reduce((a, c) => a + (c.points || 0), 0);
        const cardsHtml = items.map(c => `
          <div class="kcard">
            <div class="kcard-top">
              <span class="kcard-id mono">${esc(c.card_id)}</span>
              <span>
                ${c.points ? `<span class="badge blue mono">${c.points}pt</span>` : ''}
                <span class="badge mono">${esc(c._scope)}</span>
              </span>
            </div>
            <div class="kcard-title">${esc(c.title)}</div>
            <div class="kcard-meta">
              ${c.owner_team ? `<span class="badge">${esc(c.owner_team)}</span>` : ''}
              ${c.pr_number ? `<span class="badge purple mono">PR #${c.pr_number}</span>` : ''}
            </div>
            ${c.result_summary ? `<div class="kcard-summary">${esc(c.result_summary)}</div>` : ''}
            ${c.blocker ? `<div class="kcard-blocker">Blocker: ${esc(c.blocker)}</div>` : ''}
          </div>
        `).join('');
        return `
          <div class="col">
            <div class="col-hdr">
              <span>${esc(col.title)}</span>
              <span class="badge ${badgeClass(col.key)} mono">${items.length}${pts ? ' · ' + pts + 'pt' : ''}</span>
            </div>
            <div class="col-body">${cardsHtml || '<div style="color:var(--muted);font-size:11.5px;">No cards</div>'}</div>
          </div>
        `;
      }).join('');

      const symMap = {};
      for (const pair of (SNAP.symphony_issues || [])) {
        if (pair[0] && pair[0].linked_pr) symMap[pair[0].linked_pr] = pair[1];
      }
      const circuits = SNAP.pr_circuits || [];
      document.getElementById('circuits-table').innerHTML = circuits.length ? `
        <table>
          <thead><tr><th>PR</th><th>Owner</th><th>Status</th><th>Symphony Phase</th><th>Head / Patch</th><th>CI</th><th>Verifier Gate</th><th>Delivery Gate</th><th>Objections</th><th>Conformity</th></tr></thead>
          <tbody>
            ${circuits.map(c => `
              <tr>
                <td class="mono"><strong>#${c.pr_number}</strong></td>
                <td>${esc(c.owner_team)}</td>
                <td><span class="badge ${badgeClass(c.status)} mono">${esc(c.status)}</span></td>
                <td><span class="badge ${badgeClass(symMap[c.pr_number] || '')} mono">${esc(symMap[c.pr_number] || '-')}</span></td>
                <td class="mono">${esc(c.head_sha.slice(0,10))} / ${esc(c.patch_hash.slice(0,10))}</td>
                <td><span class="badge ${badgeClass(c.ci_state)} mono">${esc(c.ci_state)}</span></td>
                <td><span class="badge ${badgeClass(c.verifier_verdict)} mono">${esc(c.verifier_verdict)}</span> ${c.verifier_team ? `<span class="mono">(${esc(c.verifier_team)})</span>` : ''}</td>
                <td><span class="badge ${badgeClass(c.delivery_verdict)} mono">${esc(c.delivery_verdict)}</span> ${c.delivery_team ? `<span class="mono">(${esc(c.delivery_team)})</span>` : ''}</td>
                <td class="mono">${c.objection_count} / ${c.max_objections} (grants ${c.judge_grants_used}/${c.max_judge_grants})</td>
                <td>${c.merge_conformity ? `<span class="badge ${badgeClass(c.merge_conformity)} mono">${esc(c.merge_conformity)}</span>` : '-'}</td>
              </tr>
            `).join('')}
          </tbody>
        </table>` : '<div style="color:var(--muted);">No tracked PR circuits.</div>';

      const seats = SNAP.teams || [];
      document.getElementById('seats-table').innerHTML = seats.length ? `
        <table>
          <thead><tr><th>Team Seat</th><th>Role</th><th>Host</th><th>CLI Client</th><th>State</th><th>Tern Pane</th><th>Epoch</th></tr></thead>
          <tbody>
            ${seats.map(t => `
              <tr>
                <td class="mono"><strong>${esc(t.team_name)}</strong></td>
                <td><span class="badge ${badgeClass(t.role)} mono">${esc(t.role)}</span></td>
                <td class="mono">${esc(t.host)}</td>
                <td class="mono">${esc(t.client)}</td>
                <td><span class="badge ${badgeClass(t.state)} mono">${esc(t.state)}</span></td>
                <td class="mono">${esc(t.pane_id || '-')}</td>
                <td class="mono">${t.epoch}</td>
              </tr>
            `).join('')}
          </tbody>
        </table>` : '<div style="color:var(--muted);">No seats registered.</div>';

      const laws = SNAP.laws || [];
      document.getElementById('laws-table').innerHTML = laws.length ? `
        <table>
          <thead><tr><th>Law ID</th><th>Ver</th><th>Title</th><th>Co-Ratifiers (Header + Pair)</th><th>Specification</th></tr></thead>
          <tbody>
            ${laws.map(l => `
              <tr>
                <td class="mono"><strong>${esc(l.law_id)}</strong></td>
                <td class="mono">v${l.version}</td>
                <td><strong>${esc(l.title)}</strong></td>
                <td class="mono">${esc(l.header_ratifier)} + ${esc(l.pair_ratifier)}</td>
                <td>${esc(l.body_en)}</td>
              </tr>
            `).join('')}
          </tbody>
        </table>` : '<div style="color:var(--muted);">No bilaterally ratified laws yet.</div>';
    }

    refresh();
    setInterval(refresh, 5000);
  </script>
</body>
</html>"#;
