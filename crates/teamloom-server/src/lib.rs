//! Authenticated Axum HTTP control plane and read-only Web Kanban & Swarm Cockpit (`/board`).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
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
        .route("/api/events", get(handle_events))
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
        .route("/api/scrum/laws", post(handle_ratify_law))
        .route("/api/durable/tasks", post(handle_create_durable))
        .route("/api/durable/park", post(handle_park_durable))
        .route("/api/durable/signal", post(handle_signal_durable))
        .route("/api/durable/restart", post(handle_restart_durable))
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
    Json(serde_json::json!({ "ok": true, "service": "teamloom" }))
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
    state: String,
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
    if !caller.is_operator
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmHeader)
        && caller.bound_team_name.as_deref() != Some(req.team_name.as_str())
    {
        return Err(TeamLoomError::Forbidden(
            "only operator, pm-header, or the seat itself can update a seat".to_string(),
        )
        .into());
    }
    if !caller.is_operator
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmHeader)
    {
        let requested_role = parse_actor_role(&req.role)?;
        if Some(requested_role) != caller.bound_role {
            return Err(TeamLoomError::Forbidden(
                "non-PM seat cannot self-escalate its role".to_string(),
            )
            .into());
        }
    }
    let rec = state.store.upsert_seat(
        &req.team_name,
        &req.role,
        &req.host,
        &req.client,
        req.session_id.as_deref(),
        req.pane_id.as_deref(),
        req.worktree.as_deref(),
        &req.state,
        req.quota_until.as_deref(),
        req.epoch,
        req.seat_token.as_deref(),
        now_epoch_ms(),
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
    let rec = state.store.send_a2a(req, now_epoch_ms())?;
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
    if !caller.is_operator
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmHeader)
        && caller.bound_role != Some(teamloom_formal::circuit::ActorRole::PmPair)
    {
        enforce_actor_matches_caller(&state, &caller, Some(&q.team))?;
    }
    let msgs = state.store.pull_inbox(
        &q.team,
        q.unread.unwrap_or(false),
        q.lease_ms,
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
    let rec = state.store.register_pr_circuit(
        req.pr_number,
        req.caller_team.as_deref(),
        caller.is_operator,
        &req.owner_team,
        &req.head_sha,
        &req.base_sha,
        req.diff_text.as_bytes(),
        req.initial_objections.unwrap_or(0),
        req.default_max_objections.unwrap_or(2),
        req.requested_max_objections,
        req.max_judge_grants.unwrap_or(2),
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
    let rec = state.store.ratify_law(
        &req.law_id,
        req.version,
        &req.title,
        &req.body_en,
        &req.header_team,
        &req.pair_team,
        now_epoch_ms(),
    )?;
    Ok(Json(rec))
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
    let rec = state
        .store
        .record_durable_restart(&req.task_id, now_epoch_ms())?;
    Ok(Json(rec))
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
    state.store.upsert_symphony_pool(&req)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn handle_upsert_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SymphonyWorkItem>,
) -> Result<impl IntoResponse, ApiError> {
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let _caller = require_bearer(&state, &headers)?;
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
    let snap = state.store.status_snapshot(now_epoch_ms())?;
    Ok(Json(snap))
}

async fn handle_board_html() -> Html<&'static str> {
    Html(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>teamloom · Read-Only Kanban & Swarm Cockpit</title>
  <style>
    body { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; background: #0d1117; color: #e6edf3; margin: 24px; }
    h1, h2 { color: #58a6ff; }
    .card { background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 16px; margin-bottom: 16px; }
    pre { overflow-x: auto; color: #c9d1d9; }
    button, input { background: #21262d; color: #e6edf3; border: 1px solid #30363d; border-radius: 6px; padding: 6px 10px; }
  </style>
</head>
<body>
  <h1>teamloom · PM Control Plane & Symphony Kanban Cockpit</h1>
  <div class="card">
    <button onclick="requestCode()">Request 12-Hex Pairing Code</button>
    <input id="tok" placeholder="Paste approved board_session_token" size="42" />
    <button onclick="saveSession()">Connect Read-Only Board</button>
    <div id="pair-msg"></div>
  </div>
  <div class="card"><h2>Live Verified Snapshot</h2><pre id="out">Not paired yet.</pre></div>
  <script>
    async function requestCode() {
      const r = await fetch('/api/board/pair', { method: 'POST' });
      const d = await r.json();
      document.getElementById('pair-msg').textContent = 'Run in terminal: ' + d.approve_command;
    }
    function saveSession() {
      const v = document.getElementById('tok').value.trim();
      document.cookie = 'teamloom_board=' + encodeURIComponent(v) + '; Path=/; SameSite=Strict';
      refresh();
    }
    async function refresh() {
      const r = await fetch('/api/board/state');
      const d = await r.json();
      document.getElementById('out').textContent = JSON.stringify(d, null, 2);
    }
    refresh();
  </script>
</body>
</html>"#,
    )
}
