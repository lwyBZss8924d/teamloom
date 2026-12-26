//! Rules of the specification that v0.1.0 (commit e6961c9) does not keep.
//!
//! Each finding states one rule and fails on that version. Copy the file to
//! crates/teamloom-server/tests/. A finding may follow a new interface, but its rule must stay.
//! Names start with the rule of TEAMLOOM-SPEC.en.md that they check. The first test is a control:
//! it passes on v0.1.0 and shows that the others do not fail because of their setup.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use teamloom_core::guard::compute_verbatim_patch_id;
use teamloom_core::runtime::{
    build_cli_launch_command, ClientKind, DaemonLaunchSpec, HostTransport, MultiplexerKind,
};
use teamloom_core::sdk::{dynamic_teamwork, DynamicTeamworkPlan, TeamworkLaneSpec};
use teamloom_core::store::now_epoch_ms;
use teamloom_core::TeamLoomStore;
use teamloom_server::build_router;
use tower::ServiceExt;
use uuid::Uuid;

const HEAD_1: &str = "1111111111111111111111111111111111111111";
const HEAD_2: &str = "2222222222222222222222222222222222222222";
const HEAD_3: &str = "3333333333333333333333333333333333333333";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn diff(new_line: &str) -> String {
    format!("diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old();\n+{new_line}\n")
}

/// A server with five teams. The credential of a team is its name with a prefix.
struct Board {
    app: Router,
    store: Arc<TeamLoomStore>,
    dir: PathBuf,
}

impl Drop for Board {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Board {
    async fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("teamloom-findings-{}", Uuid::new_v4()));
        let store = Arc::new(TeamLoomStore::open_in_memory(&dir, "key-operator").expect("store"));
        let board = Self {
            app: build_router(store.clone()),
            store,
            dir,
        };
        for (team, role) in [
            ("header", "pm-header"),
            ("pair", "pm-pair"),
            ("author", "builder"),
            ("other-builder", "builder"),
            ("verifier", "pr-verifier"),
            ("delivery", "delivery-reviewer"),
        ] {
            let (status, _) = board
                .seat("operator", team, role, &format!("key-{team}"))
                .await;
            assert_eq!(status, StatusCode::OK);
        }
        board
    }

    async fn call(
        &self,
        method: Method,
        caller: &str,
        path: &str,
        body: Body,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer key-{caller}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, caller: &str, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, caller, path, Body::from(body.to_string()))
            .await
    }

    async fn seat(&self, caller: &str, team: &str, role: &str, key: &str) -> (StatusCode, Value) {
        let body = json!({
            "team_name": team, "role": role, "host": "host-1", "client": "claude",
            "state": "active", "seat_token": key,
        });
        self.post(caller, "/api/swarm/seats", body).await
    }

    /// Registers change 7 of the author and returns the digest of its patch.
    async fn register(&self) -> String {
        let body = json!({
            "pr_number": 7, "caller_team": "header", "owner_team": "author",
            "head_sha": HEAD_1, "base_sha": BASE, "diff_text": diff("good();"),
        });
        let (status, change) = self.post("header", "/api/scrum/circuits", body).await;
        assert_eq!(status, StatusCode::OK);
        let (sync, record) = self.push("operator", HEAD_1, &diff("good();")).await;
        assert_eq!(sync, StatusCode::OK);
        assert_eq!(record["patch_hash"], change["patch_hash"]);
        change["patch_hash"]
            .as_str()
            .expect("patch_hash")
            .to_string()
    }

    async fn review(&self, team: &str, delivery: bool, patch: &str, verdict: &str) -> StatusCode {
        let body = json!({
            "pr_number": 7, "is_delivery_gate": delivery, "reviewer_team": team,
            "target_patch_hash": patch, "verdict": verdict,
        });
        self.post(team, "/api/scrum/review", body).await.0
    }

    async fn push(&self, caller: &str, head: &str, diff_text: &str) -> (StatusCode, Value) {
        let body = json!({
            "pr_number": 7, "new_head_sha": head, "new_base_sha": BASE, "diff_text": diff_text,
        });
        self.post(caller, "/api/scrum/sync-head", body).await
    }

    async fn ci(&self, caller: &str, head: &str) -> StatusCode {
        let body = json!({ "pr_number": 7, "target_head_sha": head, "ci_state": "success" });
        self.post(caller, "/api/scrum/ci", body).await.0
    }

    async fn merged(&self, caller: &str, head: &str) -> StatusCode {
        let body = json!({ "pr_number": 7, "merged_head_sha": head, "merge_commit_sha": MERGE });
        self.post(caller, "/api/scrum/observe-merge", body).await.0
    }

    async fn permit(&self) -> StatusCode {
        let body = json!({ "pr_number": 7, "requester_team": "header" });
        self.post("header", "/api/scrum/merge-permit", body).await.0
    }

    /// Adds two pools, the first with the given budget, and one item.
    async fn item(&self, budget_ms: u64, fields: Value) {
        for (number, name, budget) in [(1, "build", budget_ms), (2, "review", 86_400_000)] {
            let body = json!({
                "pool_num": number, "pool_id": name, "is_review_pool": number == 2,
                "budget_cap_ms": budget, "used_ms": 0,
            });
            let (status, _) = self.post("operator", "/api/symphony/pools", body).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, _) = self
            .post("operator", "/api/symphony/issues", self.work_item(fields))
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    fn work_item(&self, fields: Value) -> Value {
        let mut item = json!({
            "issue_id": "ITEM-1", "title": "An item", "is_pr_kind": false, "linked_pr": null,
            "stored_phase": "prepare", "stage": "backlog", "builder_pool": 1, "review_pool": 2,
            "weight_points": 5, "version": 1, "holder_team": null, "builder_actor_num": null,
            "lease_expires_ms": null, "dependencies": [], "accepted": false,
        });
        for (key, value) in fields.as_object().expect("fields") {
            item[key] = value.clone();
        }
        item
    }

    async fn send(&self, from: &str, to: &str, kind: &str, parent: Option<&str>) -> String {
        let body = json!({
            "from_team": from, "to_team": to, "kind": kind, "in_reply_to": parent,
            "subject": "A message", "body_en": "Please read this.", "attachments": [],
            "ttl_ms": 3_600_000, "request_wake": false,
        });
        let (status, message) = self.post(from, "/api/a2a/send", body).await;
        assert_eq!(status, StatusCode::OK);
        message["msg_id"].as_str().expect("msg_id").to_string()
    }

    async fn unread(&self, caller: &str, team: &str, lease_ms: u64) -> usize {
        let path = format!("/api/a2a/inbox?team={team}&unread=true&lease_ms={lease_ms}");
        let (_, inbox) = self.call(Method::GET, caller, &path, Body::empty()).await;
        inbox["messages"].as_array().map_or(0, Vec::len)
    }

    /// Creates task "run-1", or returns it as it is now.
    async fn task(&self) -> Value {
        let body = json!({ "task_id": "run-1", "owner_team": "header" });
        self.post("header", "/api/durable/tasks", body).await.1
    }
}

fn refused(status: StatusCode) -> bool {
    status.is_client_error()
}

#[tokio::test]
async fn control_a_reviewed_change_can_be_merged() {
    let board = Board::new().await;
    let patch = board.register().await;
    assert_eq!(board.permit().await, StatusCode::CONFLICT);
    assert_eq!(
        board.review("verifier", false, &patch, "pass").await,
        StatusCode::OK
    );
    assert_eq!(
        board.review("delivery", true, &patch, "pass").await,
        StatusCode::OK
    );
    assert_eq!(board.ci("operator", HEAD_1).await, StatusCode::OK);
    assert_eq!(board.permit().await, StatusCode::OK);
    assert_eq!(board.merged("operator", HEAD_1).await, StatusCode::OK);
}

#[tokio::test]
async fn t2_an_author_does_not_choose_its_own_limits() {
    let board = Board::new().await;
    let body = json!({
        "pr_number": 7, "caller_team": "author", "owner_team": "author", "head_sha": HEAD_1,
        "base_sha": BASE, "diff_text": diff("good();"), "default_max_objections": 1_000_000,
        "max_judge_grants": 1_000_000,
    });
    let (status, change) = board.post("author", "/api/scrum/circuits", body).await;
    assert!(
        refused(status) || change["max_objections"].as_u64() <= Some(10),
        "{change}"
    );
}

#[tokio::test]
async fn t3_an_author_does_not_report_its_own_ci() {
    let board = Board::new().await;
    board.register().await;
    assert!(refused(board.ci("author", HEAD_1).await));
}

#[tokio::test]
async fn t3_code_that_nobody_reviewed_gets_no_permit() {
    let board = Board::new().await;
    let patch = board.register().await;
    board.review("verifier", false, &patch, "pass").await;
    board.review("delivery", true, &patch, "pass").await;
    // The author pushes other code and reports the reviewed diff for it.
    board.push("author", HEAD_2, &diff("good();")).await;
    board.ci("author", HEAD_2).await;
    assert!(refused(board.permit().await));
}

#[test]
fn t3_the_patch_digest_covers_every_commit() {
    // The format of "gh pr diff --patch" and "git format-patch --stdout".
    let series = |second: &str| {
        let line = "Mon Sep 17 00:00:00 2001\nSubject: [PATCH] step\n\n";
        format!(
            "From {HEAD_1} {line}{}\nFrom {HEAD_2} {line}{}",
            diff("good();"),
            diff(second)
        )
    };
    let digest = |text: String| {
        compute_verbatim_patch_id(text.as_bytes())
            .expect("digest")
            .0
    };
    assert_ne!(digest(series("harmless();")), digest(series("harmful();")));
}

#[tokio::test]
async fn t4_a_team_does_not_report_a_merge() {
    let board = Board::new().await;
    board.register().await;
    assert!(refused(board.merged("author", HEAD_1).await));
}

#[tokio::test]
async fn t5_only_a_reviewer_can_open_a_gate() {
    let board = Board::new().await;
    let patch = board.register().await;
    assert!(refused(
        board.review("other-builder", false, &patch, "pass").await
    ));
}

#[tokio::test]
async fn t6_a_law_needs_the_consent_of_both_seats() {
    let board = Board::new().await;
    let body = json!({
        "law_id": "LAW-01", "version": 1, "title": "A law", "body_en": "Anything goes.",
        "header_team": "header", "pair_team": "pair",
    });
    let (status, _) = board.post("author", "/api/scrum/laws", body).await;
    assert!(refused(status));
}

#[tokio::test]
async fn t6_the_header_cannot_act_as_the_judge() {
    let board = Board::new().await;
    board.register().await;
    // The header replaces the credential of the pair by one that it knows.
    board.seat("header", "pair", "pm-pair", "key-taken").await;
    let body = json!({ "pr_number": 7, "caller_team": "pair", "rationale_en": "One more." });
    let (status, _) = board.post("taken", "/api/scrum/judge-grant", body).await;
    assert!(refused(status));
}

#[tokio::test]
async fn t6_a_judge_accepts_only_an_objection_that_exists() {
    let board = Board::new().await;
    let patch = board.register().await;
    let body = json!({
        "pr_number": 7, "caller_team": "pair", "target_patch_hash": patch,
        "rationale_en": "Accepted before anybody has reviewed it.",
    });
    board
        .post("pair", "/api/scrum/judge-accept-residuals", body)
        .await;
    board.review("verifier", false, &patch, "hold").await;
    board.review("delivery", true, &patch, "pass").await;
    board.ci("operator", HEAD_1).await;
    assert!(refused(board.permit().await));
}

#[tokio::test]
async fn t8_history_attributes_changes_without_recording_content_or_retries() {
    let board = Board::new().await;
    let msg = board.send("header", "author", "question", None).await;
    let history = |since| board.store.list_audit_events(since, 100).expect("history");
    let cursor = history(0).last().expect("send").event_seq;
    assert_eq!(board.unread("author", "author", 0).await, 1);
    assert_eq!(board.unread("author", "author", 60_000).await, 1);
    assert_eq!(board.unread("author", "author", 60_000).await, 0);
    let ack = json!({"actor_team": "author", "msg_id": msg});
    assert!(refused(
        board.post("header", "/api/a2a/ack", ack.clone()).await.0
    ));
    let task = json!({"task_id": "job", "owner_team": "header"});
    let wait = json!({"task_id": "job", "policy": "all", "wait_signals": [["done","private-key"]]});
    let signal = json!({
        "task_id": "job", "signal_name": "done", "signal_key": "private-key",
        "payload": "private-result",
    });
    let file = json!({"rel_path": "private-file.md", "content_utf8": "private-data"});
    let law = json!({
        "law_id": "rule", "version": 1, "title": "private-title", "body_en": "private-text",
        "header_team": "header", "pair_team": "pair",
    });
    for (actor, path, body) in [
        ("author", "/api/a2a/ack", ack),
        ("header", "/api/durable/tasks", task),
        ("header", "/api/durable/park", wait),
        ("author", "/api/durable/signal", signal),
        ("author", "/api/workspace/artifacts", file),
        ("pair", "/api/scrum/laws", law),
    ] {
        for _ in 0..2 {
            assert!(board.post(actor, path, body.clone()).await.0.is_success());
        }
    }
    board
        .post("operator", "/api/durable/restart", json!({"task_id":"job"}))
        .await;
    let events = history(cursor);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.actor.as_str(), &e.detail["action"]))
            .collect::<Vec<_>>(),
        [
            ("author", &json!("lease_a2a")),
            ("author", &json!("ack_a2a")),
            ("header", &json!("create_durable_task")),
            ("header", &json!("park_durable_task")),
            ("author", &json!("deliver_durable_signal")),
            ("author", &json!("put_shared_artifact")),
            ("pair", &json!("submit_law_consent")),
            ("operator", &json!("record_durable_restart")),
        ]
    );
    let visible = json!(events).to_string();
    for text in ["private-", "A message", "Please read this."] {
        assert!(!visible.contains(text));
    }
}

#[tokio::test]
async fn t9_passing_a_task_on_does_not_settle_it() {
    let board = Board::new().await;
    let task = board.send("header", "author", "dispatch", None).await;
    board.send("author", "header", "handoff", Some(&task)).await;
    assert_eq!(board.unread("author", "author", 0).await, 1);
}

#[tokio::test]
async fn t9_reading_the_mail_of_another_team_hides_nothing() {
    let board = Board::new().await;
    board.send("header", "author", "dispatch", None).await;
    board.unread("header", "author", 9_000_000_000_000).await;
    assert_eq!(board.unread("author", "author", 0).await, 1);
}

#[tokio::test]
async fn t10_a_wait_ends_at_its_deadline() {
    let board = Board::new().await;
    board.task().await;
    let body = json!({
        "task_id": "run-1", "policy": "any", "wait_signals": [["review", "7"]],
        "until_ms": now_epoch_ms() + 20,
    });
    let (status, _) = board.post("header", "/api/durable/park", body).await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_ne!(board.task().await["status"], "sleeping");
}

#[tokio::test]
async fn t10_a_wait_says_what_was_signalled() {
    let board = Board::new().await;
    board.task().await;
    let wait = json!({ "task_id": "run-1", "policy": "any", "wait_signals": [["review", "7"]] });
    board.post("header", "/api/durable/park", wait).await;
    let signal = json!({
        "task_id": "run-1", "signal_name": "review", "signal_key": "7",
        "payload": { "report": "report-41" },
    });
    let (status, answer) = board.post("verifier", "/api/durable/signal", signal).await;
    assert_eq!(status, StatusCode::OK);
    let task = board.task().await;
    assert!(answer.to_string().contains("report-41") || task.to_string().contains("report-41"));
}

#[tokio::test]
async fn t10_a_restarted_run_finds_its_finished_wait() {
    let board = Board::new().await;
    let plan = DynamicTeamworkPlan {
        run_id: "run-2".to_string(),
        scope: "sprint-1".to_string(),
        pm_header_team: "header".to_string(),
        lanes: vec![TeamworkLaneSpec {
            lane_id: "lane-1".to_string(),
            target_team: "author".to_string(),
            subject: "A lane".to_string(),
            brief_en: "Build the lane.".to_string(),
        }],
        deadline_ms: None,
    };
    dynamic_teamwork(&board.store, &plan, 1_000).expect("first start");
    board
        .store
        .deliver_durable_signal("run-2", "lane_done", "lane-1", &json!({}), 2_000)
        .expect("signal");
    // The process stops before it has used the result, and starts again.
    let restarted = dynamic_teamwork(&board.store, &plan, 3_000);
    assert!(restarted.is_ok(), "{restarted:?}");
}

#[tokio::test]
async fn s2_a_builder_does_not_accept_its_own_item() {
    let board = Board::new().await;
    let seats = board.store.list_seats(0).expect("seats");
    let author = seats
        .iter()
        .find(|seat| seat.team_name == "author")
        .expect("author")
        .team_num;
    let fields =
        json!({ "stored_phase": "accept", "stage": "active", "builder_actor_num": author });
    board.item(86_400_000, fields).await;
    let body = json!({ "issue_id": "ITEM-1", "expected_version": 1, "reviewer_team": "verifier" });
    let (status, _) = board.post("author", "/api/symphony/accept", body).await;
    assert!(refused(status));
}

#[tokio::test]
async fn s4_the_service_measures_the_time_of_a_worker() {
    let board = Board::new().await;
    board.item(10, json!({})).await;
    let claim = json!({ "issue_id": "ITEM-1", "holder_team": "author" });
    let (status, first) = board
        .post("author", "/api/symphony/claim", claim.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let done = json!({
        "issue_id": "ITEM-1", "expected_version": first["item"]["version"], "elapsed_ms": 0,
    });
    board
        .post("author", "/api/symphony/complete-phase", done)
        .await;
    // The budget of 10 ms is used up.
    assert!(refused(
        board.post("author", "/api/symphony/claim", claim).await.0
    ));
}

#[tokio::test]
async fn s7_a_team_does_not_write_the_state_of_an_item() {
    let board = Board::new().await;
    board.item(86_400_000, json!({})).await;
    let done = board.work_item(json!({ "stage": "accepted", "accepted": true, "version": 9 }));
    assert!(refused(
        board.post("author", "/api/symphony/issues", done).await.0
    ));
}

#[tokio::test]
async fn s7_a_tripped_change_is_not_ready_to_merge() {
    let board = Board::new().await;
    board
        .item(
            86_400_000,
            json!({ "is_pr_kind": true, "linked_pr": 7, "stored_phase": "review" }),
        )
        .await;
    let first = board.register().await;
    board.review("verifier", false, &first, "hold").await;
    let (_, second) = board.push("operator", HEAD_2, &diff("better();")).await;
    let second = second["patch_hash"].as_str().expect("patch_hash");
    board.review("verifier", false, second, "hold").await;
    board.push("operator", HEAD_3, &diff("good();")).await;
    assert_eq!(
        board.review("verifier", false, &first, "hold").await,
        StatusCode::CONFLICT
    );
    board.review("verifier", false, &first, "pass").await;
    board.review("delivery", true, &first, "pass").await;
    board.ci("operator", HEAD_3).await;
    let view = board.store.status_snapshot(now_epoch_ms()).expect("view");
    assert_eq!(view.pr_circuits[0].status, "tripped_gate_loop");
    assert_ne!(view.symphony_issues[0].1, "merge");
}

#[test]
fn o4_opening_the_store_does_not_replace_the_operator() {
    let dir = std::env::temp_dir().join(format!("teamloom-findings-{}", Uuid::new_v4()));
    let open = |key| TeamLoomStore::open(&dir.join("board.sqlite"), &dir.join("shared"), Some(key));
    drop(open("key-owner").expect("store"));
    let taken = open("key-stranger").is_ok_and(|s| s.authenticate_token("key-stranger").is_ok());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!taken);
}

#[tokio::test]
async fn o6_no_secret_is_stored_anywhere() {
    let board = Board::new().await;
    board.task().await;
    // Put together here, so that no scanner takes this file for a leak.
    let secret = format!("ghp{}{}", '_', "x".repeat(36));
    let signal = json!({
        "task_id": "run-1", "signal_name": "review", "signal_key": "7", "payload": secret,
    });
    assert!(refused(
        board
            .post("verifier", "/api/durable/signal", signal)
            .await
            .0
    ));
    let file = json!({ "rel_path": "notes.md", "content_utf8": secret });
    assert!(refused(
        board
            .post("verifier", "/api/workspace/artifacts", file)
            .await
            .0
    ));
}

#[test]
fn o7_agents_keep_their_permission_prompts() {
    for client in [
        ClientKind::Claude,
        ClientKind::Agy,
        ClientKind::Codex,
        ClientKind::CodexTest,
    ] {
        let command = build_cli_launch_command(&DaemonLaunchSpec {
            team_name: "author".to_string(),
            host_name: "host-1".to_string(),
            transport: HostTransport::Local,
            multiplexer: MultiplexerKind::Tmux,
            client,
            worktree_dir: "work".to_string(),
            session_id: None,
            cloud_env: None,
        })
        .expect("command");
        assert!(!command.contains("--dangerously"), "{command}");
    }
}

#[tokio::test]
async fn t3_old_pass_cannot_clear_a_new_hold_or_spend_a_judge_grant() {
    let board = Board::new().await;
    let patch = board.register().await;
    board.push("operator", HEAD_1, &diff("good();")).await;
    for (verdict, report, count) in [("pass", "a", 0), ("hold", "b", 1), ("pass", "a", 1)] {
        let body = json!({
            "pr_number":7, "is_delivery_gate":false, "reviewer_team":"verifier",
            "target_patch_hash":patch, "verdict":verdict, "report":report.repeat(64)
        });
        let (status, row) = board.post("verifier", "/api/scrum/review", body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["objection_count"], count);
        if verdict == "hold" {
            let (status,waived) = board.post("pair","/api/scrum/judge-accept-residuals",json!({
                "pr_number":7,"caller_team":"pair","target_patch_hash":patch,"rationale_en":"Accepted."
            })).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(waived["judge_grants_used"], 0);
        } else if count == 1 {
            assert_eq!(row["verifier_verdict"], "hold");
            assert_eq!(row["residual_accepted_patch_hash"], patch);
        }
    }
    assert!(refused(
        board.review("verifier", false, &patch, "pass").await
    ));
    let (status, row) = board
        .post(
            "verifier",
            "/api/scrum/review",
            json!({
                "pr_number":7,"is_delivery_gate":false,"reviewer_team":"verifier",
                "target_patch_hash":patch, "verdict":"hold","report":"b".repeat(64)
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["residual_accepted_patch_hash"], patch);
}

#[tokio::test]
async fn plan_edits_require_operator_version_and_unclaimed_weight() {
    let board = Board::new().await;
    board.item(60_000, json!({})).await;
    let edit = "/api/symphony/edit-issue";
    let patch = json!({"issue_id":"ITEM-1", "expected_version":1,"weight_points":8});
    assert_eq!(
        board.post("author", edit, patch.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(board.post("operator", edit, patch).await.1["version"], 2);
    let changed = board.work_item(json!({"weight_points":9}));
    assert_eq!(
        board
            .post("operator", "/api/symphony/issues", changed)
            .await
            .0,
        StatusCode::CONFLICT
    );
    let original = board.work_item(json!({}));
    let replay = board
        .post("operator", "/api/symphony/issues", original)
        .await
        .1;
    assert_eq!(replay["item"]["weight_points"], 8);
    let mut link = json!({"issue_id":"ITEM-1", "expected_version":1,"linked_pr":7});
    assert_eq!(
        board.post("operator", edit, link.clone()).await.0,
        StatusCode::CONFLICT
    );
    link["expected_version"] = json!(2);
    assert_eq!(board.post("operator", edit, link).await.1["linked_pr"], 7);
    let relink = json!({"issue_id":"ITEM-1", "expected_version":3,"linked_pr":8});
    assert_eq!(
        board.post("operator", edit, relink).await.0,
        StatusCode::CONFLICT
    );
    let claim = json!({"issue_id":"ITEM-1","holder_team":"author"});
    assert_eq!(
        board.post("author", "/api/symphony/claim", claim).await.0,
        StatusCode::OK
    );
    let lease = json!({"issue_id":"ITEM-1","expected_version":4});
    for other in ["operator", "other-builder"] {
        assert!(refused(
            board
                .post(other, "/api/symphony/complete-phase", lease.clone())
                .await
                .0
        ));
    }
    let change = json!({"issue_id":"ITEM-1","expected_version":4,"weight_points":42});
    assert_eq!(
        board.post("operator", edit, change).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        board
            .post("author", "/api/symphony/complete-phase", lease)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn imported_items_use_repository_truth_and_exclude_the_change_owner() {
    let board = Board::new().await;
    board
        .item(60_000, json!({"linked_pr":7, "stored_phase":"review"}))
        .await;
    let claim = |actor| json!({"issue_id":"ITEM-1", "holder_team":actor});
    let path = "/api/symphony/claim";
    assert_eq!(
        board.post("verifier", path, claim("verifier")).await.0,
        StatusCode::CONFLICT
    );
    let hash = board.register().await;
    assert_eq!(
        board.post("verifier", path, claim("verifier")).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        board.review("verifier", false, &hash, "pass").await,
        StatusCode::OK
    );
    assert_eq!(
        board.review("delivery", true, &hash, "pass").await,
        StatusCode::OK
    );
    assert_eq!(board.ci("operator", HEAD_1).await, StatusCode::OK);
    assert_eq!(board.permit().await, StatusCode::OK);
    assert_eq!(board.merged("operator", HEAD_1).await, StatusCode::OK);
    assert_eq!(
        board.post("author", path, claim("author")).await.0,
        StatusCode::CONFLICT
    );
    let (status, lease) = board.post("verifier", path, claim("verifier")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(lease["effective_phase"], "Lab");
}

#[tokio::test]
async fn independent_target_then_merge_supersede_advisory_pr_bases() {
    let board = Board::new().await;
    let path = "/api/scrum/observe-target";
    let tip = json!({"target_tip_sha":HEAD_2});
    assert!(refused(board.post("author", path, tip.clone()).await.0));
    assert_eq!(
        board.post("operator", path, tip.clone()).await.0,
        StatusCode::OK
    );
    // Neither registration nor an older PR sync can move the target backward.
    let patch = board.register().await;
    assert_eq!(
        board.review("verifier", false, &patch, "pass").await,
        StatusCode::OK
    );
    assert_eq!(
        board.review("delivery", true, &patch, "pass").await,
        StatusCode::OK
    );
    assert_eq!(board.ci("operator", HEAD_1).await, StatusCode::OK);
    assert_eq!(board.permit().await, StatusCode::CONFLICT);
    let mut sync = json!({"pr_number":7,"new_head_sha":HEAD_3,
        "new_base_sha":HEAD_2,"target_tip_sha":BASE,"diff_text":diff("good();")});
    assert_eq!(
        board
            .post("operator", "/api/scrum/sync-head", sync.clone())
            .await
            .0,
        StatusCode::OK
    );
    let ci = json!({"pr_number":7,"target_head_sha":HEAD_3,"ci_state":"success"});
    assert_eq!(
        board.post("operator", "/api/scrum/ci", ci.clone()).await.1["repository_check"],
        "pending"
    );
    assert_eq!(board.permit().await, StatusCode::CONFLICT);
    board
        .store
        .observe_target(HEAD_2, 1)
        .expect("observation by commit order");
    assert_eq!(
        board.post("operator", "/api/scrum/ci", ci).await.1["repository_check"],
        "success"
    );
    // A separately observed merge becomes the newest target even without an explicit tip.
    let other = json!({"pr_number":8,"caller_team":"header","owner_team":"author",
        "head_sha":HEAD_1,"base_sha":BASE,"diff_text":diff("other();")});
    assert_eq!(
        board.post("header", "/api/scrum/circuits", other).await.0,
        StatusCode::OK
    );
    board
        .store
        .observe_pr_merge(8, HEAD_1, MERGE, 1)
        .expect("observe actual merge");
    assert_eq!(board.permit().await, StatusCode::CONFLICT);
    sync["new_head_sha"] = json!(HEAD_1);
    sync["new_base_sha"] = json!(MERGE);
    sync["target_tip_sha"] = Value::Null;
    assert_eq!(
        board.post("operator", "/api/scrum/sync-head", sync).await.0,
        StatusCode::OK
    );
    assert_eq!(board.ci("operator", HEAD_1).await, StatusCode::OK);
    assert_eq!(board.permit().await, StatusCode::OK);
}

#[tokio::test]
async fn repository_reporting_is_separate_from_registration_review_and_operator_control() {
    let mut board = Board::new().await;
    for forbidden in ["", "key-operator", "key-verifier"] {
        assert!(board
            .store
            .as_ref()
            .clone()
            .with_repository_token(forbidden)
            .is_err());
    }
    let reporter = board
        .store
        .as_ref()
        .clone()
        .with_repository_token("key-repository")
        .expect("reporter");
    board.app = build_router(Arc::new(reporter));
    assert!(refused(
        board
            .seat("operator", "stranger", "pr-verifier", "key-repository")
            .await
            .0
    ));
    assert_eq!(
        board
            .seat("operator", "stranger", "pr-verifier", "key-stranger")
            .await
            .0,
        StatusCode::OK
    );
    assert!(refused(
        board
            .call(Method::GET, "repository", "/api/status", Body::empty())
            .await
            .0
    ));

    for (actor, status) in [
        ("operator", StatusCode::FORBIDDEN),
        ("repository", StatusCode::OK),
    ] {
        assert_eq!(
            board
                .post(
                    actor,
                    "/api/scrum/observe-target",
                    json!({"target_tip_sha":BASE})
                )
                .await
                .0,
            status
        );
    }
    let register = json!({
        "pr_number": 7, "caller_team": "header", "owner_team": "author",
        "verifier_team":"verifier","delivery_team":"delivery",
        "head_sha": HEAD_1, "base_sha": BASE, "diff_text": diff("one();")
    });
    let mut other = register.clone();
    other["caller_team"] = json!("stranger");
    assert!(refused(
        board.post("stranger", "/api/scrum/circuits", other).await.0
    ));
    let (status, draft) = board.post("header", "/api/scrum/circuits", register).await;
    assert_eq!(status, StatusCode::OK);
    let proposed = draft["patch_hash"].as_str().expect("advisory digest");
    assert!(refused(
        board.review("verifier", false, proposed, "pass").await
    ));
    assert!(refused(board.ci("repository", HEAD_1).await));
    assert!(refused(
        board.push("operator", HEAD_1, &diff("one();")).await.0
    ));
    let (status, synced) = board.push("repository", HEAD_1, &diff("two();")).await;
    assert_eq!(status, StatusCode::OK);
    let patch = synced["patch_hash"].as_str().expect("trusted digest");
    assert_ne!(patch, proposed);
    assert!(refused(
        board.review("verifier", false, proposed, "pass").await
    ));
    assert!(refused(
        board.review("stranger", false, patch, "hold").await
    ));
    for caller in ["operator", "repository"] {
        assert!(refused(
            board
                .post(
                    caller,
                    "/api/scrum/review",
                    json!({
                        "pr_number":7,"is_delivery_gate":false,"reviewer_team":"verifier",
                        "target_patch_hash":patch,"verdict":"pass"
                    })
                )
                .await
                .0
        ));
    }
    assert!(refused(board.ci("operator", HEAD_1).await));
    assert_eq!(
        board.review("verifier", false, patch, "pass").await,
        StatusCode::OK
    );
    assert_eq!(
        board.review("delivery", true, patch, "pass").await,
        StatusCode::OK
    );
    let ci = json!({"pr_number":7,"target_head_sha":HEAD_1,"ci_state":"success"});
    let (code, payload) = board.post("repository", "/api/scrum/ci", ci.clone()).await;
    assert_eq!(code, StatusCode::OK, "{payload}");
    assert_eq!(payload["repository_check"], "success", "{payload}");
    assert_eq!(
        board
            .seat("operator", "verifier", "builder", "key-verifier")
            .await
            .0,
        StatusCode::OK
    );
    assert!(refused(board.permit().await));
    assert!(refused(
        board.review("verifier", false, patch, "pass").await
    ));
    assert_eq!(
        board
            .post("repository", "/api/scrum/ci", ci.clone())
            .await
            .1["repository_check"],
        "pending"
    );
    assert_eq!(
        board.review("verifier", false, patch, "hold").await,
        StatusCode::OK
    );
    assert_eq!(
        board.post("repository", "/api/scrum/ci", ci).await.1["repository_check"],
        "failure"
    );
    assert!(refused(board.permit().await));
    assert!(refused(board.merged("operator", HEAD_1).await));
    assert_eq!(board.merged("repository", HEAD_1).await, StatusCode::OK);
}

#[tokio::test]
async fn admin_can_neither_sign_a_seat_message_nor_ack_as_its_addressee() {
    let board = Board::new().await;
    let envelope = json!({"from_team":"header","to_team":"author","kind":"dispatch","in_reply_to":null,
        "subject":"Work","body_en":"Please review.","attachments":[],"ttl_ms":3600000,"request_wake":false});
    assert_eq!(
        board.post("operator", "/api/a2a/send", envelope).await.0,
        StatusCode::FORBIDDEN
    );
    let id = board.send("header", "author", "progress", None).await;
    let ack = json!({"msg_id":id,"actor_team":"author"});
    assert_eq!(
        board.post("operator", "/api/a2a/ack", ack.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        board.post("author", "/api/a2a/ack", ack).await.0,
        StatusCode::OK
    );
}
