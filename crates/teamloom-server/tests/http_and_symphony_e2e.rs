//! HTTP Control Plane, Per-Seat Auth (`C17`), Unified Symphony + PR Circuit 7-Phase View,
//! Compare-And-Set Scrum Kanban, and 12-Hex Browser Cockpit Pairing E2E Tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use tower::ServiceExt;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, std::io::Error> {
        let p = std::env::temp_dir().join(format!("teamloom-e2e-{}", Uuid::new_v4()));
        fs::create_dir_all(&p)?;
        Ok(Self(p))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
use teamloom_core::TeamLoomStore;
use teamloom_formal::kanban_cas::KanbanCardState;
use teamloom_formal::symphony::{SymphonyPhase, SymphonyStage};
use teamloom_server::build_router;
use teamloom_symphony::{KanbanCard, SymphonyPoolSpec, SymphonyWorkItem, WorkflowPolicy};

const HEAD_1: &str = "1111222233334444555566667777888899990000";
const BASE_1: &str = "0000999988887777666655554444333322221111";
const MERGE_1: &str = "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcd";

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b).expect("json vec")))
            .expect("req")
    } else {
        builder.body(Body::empty()).expect("empty req")
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1_048_576).await.expect("bytes");
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({}));
    (status, json)
}

#[tokio::test]
async fn http_auth_symphony_single_truth_pipeline_kanban_cas_and_board_pairing() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(
        TeamLoomStore::open_in_memory(tmp.path(), "operator-master-token").expect("store"),
    );
    let app = build_router(store.clone());

    // 1. Public `/health` works, while `/api/status` rejects unauthenticated requests (`C17`).
    let (st_health, _) = send_json(&app, Method::GET, "/health", None, None, None).await;
    assert_eq!(st_health, StatusCode::OK);
    let (st_unauth, _) = send_json(&app, Method::GET, "/api/status", None, None, None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // 2. Register seats with per-seat tokens via Operator token.
    for (team, role, tok) in [
        ("header-1", "pm-header", "tok-h1"),
        ("pair-1", "pm-pair", "tok-p1"),
        ("builder-1", "builder", "tok-b1"),
        ("verifier-1", "pr-verifier", "tok-v1"),
        ("delivery-1", "delivery-reviewer", "tok-d1"),
    ] {
        let (st, _) = send_json(
            &app,
            Method::POST,
            "/api/swarm/seats",
            Some("operator-master-token"),
            None,
            Some(serde_json::json!({
                "team_name": team,
                "role": role,
                "host": "node-1",
                "client": "claude",
                "state": "active",
                "seat_token": tok,
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 3. Per-seat token `tok-b1` CANNOT spoof `from_team = "header-1"` (`403 Forbidden`)!
    let (st_spoof, _) = send_json(
        &app,
        Method::POST,
        "/api/a2a/send",
        Some("tok-b1"),
        None,
        Some(serde_json::json!({
            "from_team": "header-1",
            "to_team": "builder-1",
            "kind": "dispatch",
            "subject": "Spoofed dispatch",
            "body_en": "Attempted impersonation.",
            "attachments": [],
            "ttl_ms": 60000,
            "request_wake": false
        })),
    )
    .await;
    assert_eq!(st_spoof, StatusCode::FORBIDDEN);

    // 4. Parse `WORKFLOW.md` policy and verify isolated worktree confinement.
    let wf = WorkflowPolicy::parse(
        "---\nproject: demo-proj\nmode: active_build\nworktree_root: lanes\n---\nWork on {{ issue_id }}",
    )
    .expect("parse WORKFLOW.md");
    let wt = wf
        .isolated_worktree_path(Path::new("/srv/repo"), "ITEM-01")
        .expect("confined worktree");
    assert_eq!(wt, Path::new("/srv/repo/lanes/ITEM-01"));
    assert!(wf
        .isolated_worktree_path(Path::new("/srv/repo"), "../escape")
        .is_err());

    // 5. Unified Symphony + PR Circuit Single-Truth 7-Phase Pipeline + Lease Timeout `Uncertain` + Points!
    store
        .upsert_symphony_pool(&SymphonyPoolSpec {
            pool_num: 1,
            pool_id: "builder-pool".to_string(),
            is_review_pool: false,
            budget_cap_ms: 86_400_000,
            used_ms: 0,
        })
        .expect("pool 1");
    store
        .upsert_symphony_pool(&SymphonyPoolSpec {
            pool_num: 2,
            pool_id: "review-pool".to_string(),
            is_review_pool: true,
            budget_cap_ms: 86_400_000,
            used_ms: 0,
        })
        .expect("pool 2");

    let (st_pr, pr_json) = send_json(
        &app,
        Method::POST,
        "/api/scrum/circuits",
        Some("tok-h1"),
        None,
        Some(serde_json::json!({
            "pr_number": 42,
            "caller_team": "header-1",
            "owner_team": "builder-1",
            "head_sha": HEAD_1,
            "base_sha": BASE_1,
            "diff_text": "diff --git a/a.rs b/a.rs\n+pub fn ok() {}\n"
        })),
    )
    .await;
    assert_eq!(st_pr, StatusCode::OK);
    let patch_hash = pr_json["patch_hash"]
        .as_str()
        .expect("patch_hash")
        .to_string();

    store
        .upsert_symphony_issue(
            &SymphonyWorkItem {
                issue_id: "ITEM-42".to_string(),
                title: "Unified Symphony PR item".to_string(),
                is_pr_kind: true,
                linked_pr: Some(42),
                stored_phase: SymphonyPhase::Prepare,
                stage: SymphonyStage::Backlog,
                builder_pool: 1,
                review_pool: 2,
                weight_points: 5,
                version: 1,
                holder_team: None,
                builder_actor_num: None,
                claimed_at_ms: None,
                lease_expires_ms: None,
                dependencies: Vec::new(),
                accepted: false,
            },
            1_000,
        )
        .expect("insert symphony item");

    // Prepare -> Join by builder-1.
    let ceilings = wf.formal_ceilings();
    let (claimed1, p1) = store
        .claim_symphony_issue("ITEM-42", "builder-1", ceilings, 500, 1_100)
        .expect("claim prepare");
    assert_eq!(p1, SymphonyPhase::Prepare);

    // Timeout sweep fences lease at t = 2_000 -> `Uncertain`! Re-claim MUST fail until verified `Recover`!
    let fenced = store.sweep_symphony_timeouts(2_000).expect("sweep");
    assert_eq!(fenced, vec!["ITEM-42".to_string()]);
    assert!(store
        .claim_symphony_issue("ITEM-42", "builder-1", ceilings, 5_000, 2_010)
        .is_err());
    assert!(store
        .recover_symphony_issue("ITEM-42", claimed1.version + 1, false, 2_020)
        .is_err());
    let recov = store
        .recover_symphony_issue("ITEM-42", claimed1.version + 1, true, 2_030)
        .expect("verified recover");

    let (claimed_prep, _) = store
        .claim_symphony_issue("ITEM-42", "builder-1", ceilings, 10_000, 2_100)
        .expect("re-claim prepare");
    assert_eq!(claimed_prep.version, recov.version + 1);
    let _after_prep = store
        .complete_symphony_phase("ITEM-42", claimed_prep.version, 100, 2_200)
        .expect("finish prepare");
    let (claimed_join, p_join) = store
        .claim_symphony_issue("ITEM-42", "builder-1", ceilings, 10_000, 2_300)
        .expect("claim join");
    assert_eq!(p_join, SymphonyPhase::Join);
    let _after_join = store
        .complete_symphony_phase("ITEM-42", claimed_join.version, 100, 2_400)
        .expect("finish join");

    // Past `Join`, Symphony's effective phase derives directly from PR #42's single `CircuitState`!
    // Reviews pending -> `Review`; reviews pass + CI pending -> `Ci`; CI success -> `Merge`; merged -> `Lab`!
    let snap_review = store.status_snapshot(2_500).expect("snap review");
    assert_eq!(snap_review.symphony_issues[0].1, "review");

    send_json(
        &app,
        Method::POST,
        "/api/scrum/review",
        Some("tok-v1"),
        None,
        Some(serde_json::json!({
            "pr_number": 42,
            "is_delivery_gate": false,
            "reviewer_team": "verifier-1",
            "target_patch_hash": patch_hash,
            "verdict": "pass"
        })),
    )
    .await;
    send_json(
        &app,
        Method::POST,
        "/api/scrum/review",
        Some("tok-d1"),
        None,
        Some(serde_json::json!({
            "pr_number": 42,
            "is_delivery_gate": true,
            "reviewer_team": "delivery-1",
            "target_patch_hash": patch_hash,
            "verdict": "pass"
        })),
    )
    .await;
    assert_eq!(
        store
            .status_snapshot(2_600)
            .expect("snap ci")
            .symphony_issues[0]
            .1,
        "ci"
    );

    send_json(
        &app,
        Method::POST,
        "/api/scrum/ci",
        Some("operator-master-token"),
        None,
        Some(serde_json::json!({
            "pr_number": 42,
            "target_head_sha": HEAD_1,
            "ci_state": "success"
        })),
    )
    .await;
    assert_eq!(
        store
            .status_snapshot(2_700)
            .expect("snap merge")
            .symphony_issues[0]
            .1,
        "merge"
    );

    send_json(
        &app,
        Method::POST,
        "/api/scrum/observe-merge",
        Some("operator-master-token"),
        None,
        Some(serde_json::json!({
            "pr_number": 42,
            "merged_head_sha": HEAD_1,
            "merge_commit_sha": MERGE_1
        })),
    )
    .await;
    assert_eq!(
        store
            .status_snapshot(2_800)
            .expect("snap lab")
            .symphony_issues[0]
            .1,
        "lab"
    );

    // Complete `Lab` -> `Accept` -> verify builder-1 CANNOT self-accept, verifier-1 accepts (+5 points), then invalidate (-5 points)!
    let (claimed_lab, p_lab) = store
        .claim_symphony_issue("ITEM-42", "verifier-1", ceilings, 10_000, 2_900)
        .expect("claim lab");
    assert_eq!(p_lab, SymphonyPhase::Lab);
    let _after_lab = store
        .complete_symphony_phase("ITEM-42", claimed_lab.version, 100, 3_000)
        .expect("complete lab");
    let (claimed_acc, p_acc) = store
        .claim_symphony_issue("ITEM-42", "verifier-1", ceilings, 10_000, 3_100)
        .expect("claim accept");
    assert_eq!(p_acc, SymphonyPhase::Accept);

    assert!(
        store
            .accept_symphony_issue("ITEM-42", claimed_acc.version, "builder-1", 3_200)
            .is_err(),
        "builder cannot self-accept"
    );
    let (accepted_item, pts) = store
        .accept_symphony_issue("ITEM-42", claimed_acc.version, "verifier-1", 3_210)
        .expect("independent accept");
    assert_eq!(pts, 5);
    let (_, pts_after_inv) = store
        .invalidate_symphony_issue("ITEM-42", accepted_item.version, 3_300)
        .expect("invalidate reverses points");
    assert_eq!(pts_after_inv, 0);

    // 6. Compare-and-set Scrum Kanban hygiene & version conflict (`LAW-03`).
    let km1 = store
        .apply_kanban_sprint(
            "SPRINT-A",
            None,
            vec![KanbanCard {
                card_id: "CARD-1".to_string(),
                pinned_resources: vec!["private-archive".into()],
                title: "Ship feature".to_string(),
                state: KanbanCardState::Done,
                owner_team: Some("builder-1".to_string()),
                pr_number: Some(42),
                points: Some(5),
                result_summary: Some("Verified E2E".to_string()),
                evidence_ref: None,
                blocker: Some("stale blocker cleared automatically".to_string()),
                done_at_ms: None,
            }],
            "header-1",
            4_000,
        )
        .expect("kanban v1");
    assert_eq!(km1.summary.version, 1);
    assert_eq!(km1.summary.done_cards, 1);
    let c1 = &km1.sprint.cards["CARD-1"];
    assert!(c1.blocker.is_none());
    assert_eq!(c1.done_at_ms, Some(4_000));
    assert!(store
        .apply_kanban_sprint("SPRINT-A", Some(99), Vec::new(), "header-1", 4_100)
        .is_err());

    // 7. 12-Hex one-time browser `/board` pairing flow.
    let (st_unpaired, _) = send_json(&app, Method::GET, "/api/board/state", None, None, None).await;
    assert_eq!(st_unpaired, StatusCode::UNAUTHORIZED);

    let (st_pair, pair_json) =
        send_json(&app, Method::POST, "/api/board/pair", None, None, None).await;
    assert_eq!(st_pair, StatusCode::OK);
    let code = pair_json["code_12hex"].as_str().expect("12-hex code");
    assert_eq!(code.len(), 12);

    let (st_app, app_json) = send_json(
        &app,
        Method::POST,
        "/api/board/approve",
        Some("tok-h1"),
        None,
        Some(serde_json::json!({ "code_12hex": code })),
    )
    .await;
    assert_eq!(st_app, StatusCode::OK);
    let board_tok = app_json["board_session_token"]
        .as_str()
        .expect("board token");

    // Reusing the one-time 12-hex code is rejected (`409 Conflict`).
    let (st_reuse, _) = send_json(
        &app,
        Method::POST,
        "/api/board/approve",
        Some("tok-h1"),
        None,
        Some(serde_json::json!({ "code_12hex": code })),
    )
    .await;
    assert_eq!(st_reuse, StatusCode::CONFLICT);

    let (st_board_ok, board_state) = send_json(
        &app,
        Method::GET,
        "/api/board/state",
        None,
        Some(&format!("teamloom_board={board_tok}")),
        None,
    )
    .await;
    assert_eq!(st_board_ok, StatusCode::OK);
    assert!(!board_state.to_string().contains("private-archive"));
    let (status, retro) =
        send_json(&app, Method::GET, "/api/retro", Some("tok-h1"), None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retro["sprints"]["SPRINT-A"]["merged"], 1);
    assert_eq!(retro["sprints"]["SPRINT-A"]["four_eye_pass"], 1);
    assert_eq!(retro["sprints"]["SPRINT-A"]["conforming"], 1);
    assert_eq!(retro["sprints"]["SPRINT-A"]["timed"], 1);
    assert_eq!(board_state["teams"].as_array().expect("teams").len(), 5);
}

#[tokio::test]
async fn cleanup_requires_a_complete_unpinned_snapshot() {
    let tmp = TempDir::new().expect("tempdir");
    let op = "test-operator";
    let store = Arc::new(TeamLoomStore::open_in_memory(tmp.path(), op).expect("store"));
    let app = build_router(store.clone());
    let path = "/api/workspace/check-cleanable";
    let check = |r: &str| Some(serde_json::json!({"resource": r}));
    let (unauthorized, _) = send_json(&app, Method::POST, path, None, None, check("v")).await;
    assert_eq!(unauthorized, StatusCode::UNAUTHORIZED);
    let card = |status: &str| -> KanbanCard {
        serde_json::from_value(serde_json::json!({
            "card_id":"keep", "title":"Verify archive", "state":status
        }))
        .expect("legacy card")
    };
    for (idx, state) in [
        "todo", "active", "review", "blocked", "done", "canceled", "active",
    ]
    .iter()
    .enumerate()
    {
        let mut item = card(state);
        if idx == 0 {
            item.pinned_resources = vec!["volume:v".into(), "/project/root".into()];
        }
        store
            .apply_kanban_sprint("work", Some(idx as u64), vec![item], "operator", 4400)
            .expect("CAS");
        let (status, _) =
            send_json(&app, Method::POST, path, Some(op), None, check("volume:v")).await;
        let free = matches!(*state, "done" | "canceled");
        assert_eq!(
            status,
            if free {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            }
        );
        for name in ["/project", "/project/root", "/project/root/file"] {
            assert_eq!(store.check_cleanable(name).is_ok(), free);
        }
        assert!(store.check_cleanable("/project/roots").is_ok());
        assert!(store.check_cleanable("/project/../root").is_err());
    }
    let mut other = card("blocked");
    other.pinned_resources = vec!["volume:v".into()];
    store
        .apply_kanban_sprint("another", None, vec![other], "operator", 4500)
        .expect("another");
    store
        .apply_kanban_sprint("work", Some(7), vec![card("done")], "operator", 4600)
        .expect("done");
    assert!(store.check_cleanable("volume:v").is_err());
}
