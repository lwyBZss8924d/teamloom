//! Read-only board policy and presentation. No mutation handler accepts this credential.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};

use axum::http::HeaderMap;
use serde_json::Value;
use teamloom_core::guard::detect_secret_pattern;
use teamloom_core::store::{KanbanProject, SystemStatusSnapshot};
use teamloom_core::TeamLoomError;
use teamloom_formal::kanban_cas::BoardPeer;
use teamloom_symphony::KanbanSprint;

#[derive(Clone, Copy)]
pub(super) struct AllowLan(pub bool);

pub(super) fn peer(addr: Option<SocketAddr>, headers: &HeaderMap) -> BoardPeer {
    // Never use a proxy's private socket or a caller-supplied IP as proof of LAN membership.
    if ["forwarded", "x-forwarded-for", "x-real-ip", "via"]
        .iter()
        .any(|name| headers.contains_key(*name))
    {
        return BoardPeer::Unknown;
    }
    match addr.map(|socket| socket.ip().to_canonical()) {
        Some(IpAddr::V4(ip)) => {
            let [a, b, _, _] = ip.octets();
            BoardPeer::V4(a, b)
        }
        Some(IpAddr::V6(ip)) => BoardPeer::V6(ip.to_bits()),
        None => BoardPeer::Unknown,
    }
}

pub(super) fn select_project(
    projects: &[KanbanProject],
    sprints: &mut Vec<KanbanSprint>,
    project: &str,
) -> Result<bool, TeamLoomError> {
    let group = projects
        .iter()
        .find(|p| p.project == project)
        .ok_or_else(|| TeamLoomError::NotFound("unknown board project".into()))?;
    sprints.retain(|sprint| group.scopes.contains(&sprint.scope));
    Ok(group.frozen)
}

pub(super) fn snapshot(
    mut snap: SystemStatusSnapshot,
    project: Option<&str>,
) -> Result<Value, TeamLoomError> {
    if let Some(project) = project {
        let frozen = select_project(&snap.kanban_projects, &mut snap.kanban_sprints, project)?;
        if frozen {
            snap.project_mode = "frozen".to_string();
        }
        let prs: BTreeSet<_> = snap
            .kanban_sprints
            .iter()
            .flat_map(|s| s.cards.values().filter_map(|c| c.pr_number))
            .collect();
        let in_scope = |scope: &str| snap.kanban_sprints.iter().any(|s| s.scope == scope);
        snap.schedule.trend.retain(|t| in_scope(&t.scope));
        snap.schedule.offers.clear();
        snap.schedule.pools.clear();
        snap.schedule.next = None;
        snap.retro.sprints.retain(|scope, _| in_scope(scope));
        snap.retro.overall = snap.retro.projects.remove(project).unwrap_or_default();
        snap.retro.projects.clear();
        snap.pr_circuits.retain(|pr| prs.contains(&pr.pr_number));
        snap.symphony_issues
            .retain(|(issue, _)| issue.linked_pr.is_some_and(|pr| prs.contains(&pr)));
        for group in &mut snap.kanban_projects {
            if group.project != project {
                group.scopes.clear();
            }
        }
    }
    let mut payload = serde_json::to_value(snap)
        .map_err(|_| TeamLoomError::Storage("cannot encode board state".into()))?;
    redact(&mut payload);
    Ok(payload)
}

// Old imported records may predate the write-time guard. Do not publish artifact paths,
// credentials in free text or worker-local metadata, including in nested projections.
fn redact(value: &mut Value) {
    match value {
        Value::Array(list) => list.iter_mut().for_each(redact),
        Value::Object(map) => {
            map.retain(|key, field| {
                if !field.is_object()
                    && (matches!(
                        key.as_str(),
                        "session_id" | "worktree" | "pinned_resources" | "evidence_ref" | "token"
                    ) || key.ends_with("_token"))
                {
                    return false;
                }
                if detect_secret_pattern(key).is_some() {
                    return false;
                }
                redact(field);
                true
            });
        }
        Value::String(text) => {
            let lower = text.to_ascii_lowercase();
            if detect_secret_pattern(text).is_some()
                || [
                    "bearer ",
                    "token=",
                    "password=",
                    "token:",
                    "file://",
                    "session_id=",
                ]
                .iter()
                .any(|marker| lower.contains(marker))
                || text.split_whitespace().any(|word| {
                    let path = word.trim_start_matches(['`', '"', '\'', '(', '[']);
                    (path.len() > 1 && path.starts_with('/'))
                        || path.starts_with("~/")
                        || path.contains(":\\")
                })
            {
                *text = "[redacted]".into();
            }
        }
        _ => {}
    }
}

/// A dedicated viewer has no pairing, authenticated API or workspace endpoints.
pub fn viewer_router(
    store: std::sync::Arc<teamloom_core::TeamLoomStore>,
    hosts: Vec<String>,
) -> axum::Router {
    use axum::{
        extract::{ConnectInfo, Request},
        http::{header, Method, StatusCode},
        middleware::{self, Next},
        response::{IntoResponse, Response},
        routing::get,
        Router,
    };
    let hosts = std::sync::Arc::new(hosts);
    Router::new()
        .route("/", get(super::handle_board_html))
        .route("/board", get(super::handle_board_html))
        .route("/api/board/state", get(super::handle_board_state))
        .with_state(super::AppState { store })
        .layer(axum::Extension(AllowLan(true)))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let hosts = hosts.clone();
            async move {
                let read = matches!(*request.method(), Method::GET | Method::HEAD);
                let mut host = request.headers().get_all(header::HOST).iter();
                let named = host
                    .next()
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|name| hosts.iter().any(|h| h.eq_ignore_ascii_case(name)))
                    && host.next().is_none();
                let addr = request
                    .extensions()
                    .get::<ConnectInfo<SocketAddr>>()
                    .map(|c| c.0);
                if !teamloom_formal::kanban_cas::viewer_allowed(
                    read,
                    named,
                    peer(addr, request.headers()),
                ) {
                    return if read {
                        StatusCode::FORBIDDEN
                    } else {
                        StatusCode::METHOD_NOT_ALLOWED
                    }
                    .into_response();
                }
                let mut response: Response = next.run(request).await;
                response.headers_mut().insert(
                    header::X_FRAME_OPTIONS,
                    axum::http::HeaderValue::from_static("DENY"),
                );
                response.headers_mut().insert(
                    header::REFERRER_POLICY,
                    axum::http::HeaderValue::from_static("no-referrer"),
                );
                response
            }
        }))
}

/// Use separate sockets. Both binds must succeed before either listener can process requests.
pub async fn serve_split(
    api: SocketAddr,
    viewer: SocketAddr,
    mut hosts: Vec<String>,
    store: std::sync::Arc<teamloom_core::TeamLoomStore>,
) -> Result<(), TeamLoomError> {
    if !api.ip().is_loopback() || viewer.ip().is_unspecified() {
        return Err(TeamLoomError::InvalidInput(
            "split mode requires loopback API and specific board address".into(),
        ));
    }
    hosts.push(viewer.to_string());
    let api_socket = tokio::net::TcpListener::bind(api).await?;
    let viewer_socket = tokio::net::TcpListener::bind(viewer).await?;
    let routes = viewer_router(store.clone(), hosts);
    let api_routes = super::build_router(store);
    tokio::select! {
        r=axum::serve(api_socket,api_routes.into_make_service_with_connect_info::<SocketAddr>())=>r?,
        r=axum::serve(viewer_socket,routes.into_make_service_with_connect_info::<SocketAddr>())=>r?,
    }
    Ok(())
}
