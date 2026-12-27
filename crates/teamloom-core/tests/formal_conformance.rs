//! Stage 3 Formal-Specification-Derived Conformance, Crash-Recovery, and Random-Trace Oracle Tests.
//!
//! Covers safety properties `T1..T12` and adversarial obligations `C1..C18`, `N1..N11`, `I1..I12`.

use std::fs;
use std::path::{Path, PathBuf};

use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self, std::io::Error> {
        let p = std::env::temp_dir().join(format!("teamloom-test-{}", Uuid::new_v4()));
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
use teamloom_core::guard::{compute_verbatim_patch_id, validate_identifier};
use teamloom_core::runtime::{
    build_cli_launch_command, build_wake_notice, ClientKind, DaemonLaunchSpec, HostTransport,
    MultiplexerKind,
};
use teamloom_core::sdk::{
    durable_step, dynamic_teamwork, pm_scrum, DynamicTeamworkPlan, TeamworkLaneSpec,
};
use teamloom_core::store::{AttachmentRef, SendA2aRequest, TeamLoomStore};
use teamloom_core::TeamLoomError;
use teamloom_formal::circuit::{witness_circuit_reachable_states, CircuitError};
use teamloom_formal::durable::{SignalDeliveryOutcome, WaitPolicy};
use teamloom_formal::seat_handoff::{
    witness_emergency_handoff_non_vacuous, ReviewerRoute, SeatError,
};

const SHA_BASE_1: &str = "1111111111111111111111111111111111111111";
const SHA_HEAD_1: &str = "aaaa111111111111111111111111111111111111";
const SHA_HEAD_2: &str = "aaaa222222222222222222222222222222222222";
const SHA_HEAD_3: &str = "aaaa333333333333333333333333333333333333";
const SHA_MERGE: &str = "ffff999999999999999999999999999999999999";

const DIFF_A: &[u8] = b"diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn v() -> i32 { 1 }\n+pub fn v() -> i32 { 2 }\n";
const DIFF_B: &[u8] = b"diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-pub fn v() -> i32 { 1 }\n+pub fn v() -> i32 { 3 }\n";

fn setup_roster(db_path: &Path, shared_path: &Path) -> TeamLoomStore {
    let store = TeamLoomStore::open(db_path, shared_path, Some("op-secret-test-token"))
        .expect("open sqlite store");
    store
        .upsert_seat(
            "pm-header-01",
            "pm-header",
            "host-a",
            "agy",
            Some("sess-h1"),
            Some("pane-101"),
            None,
            "active",
            None,
            None,
            Some("tok-header-01"),
            1_000,
        )
        .expect("register pm-header");
    store
        .upsert_seat(
            "pm-pair-01",
            "pm-pair",
            "host-b",
            "claude",
            Some("sess-p1"),
            Some("pane-102"),
            None,
            "active",
            None,
            None,
            Some("tok-pair-01"),
            1_000,
        )
        .expect("register pm-pair");
    for (name, role) in [
        ("builder-01", "builder"),
        ("verifier-01", "pr-verifier"),
        ("verifier-02", "pr-verifier"),
        ("delivery-01", "delivery-reviewer"),
        ("pm-candidate-02", "builder"),
    ] {
        store
            .upsert_seat(
                name,
                role,
                "host-b",
                "claude",
                None,
                None,
                None,
                "idle",
                None,
                None,
                Some(&format!("tok-{name}")),
                1_000,
            )
            .expect("register seat");
    }
    store
}

#[test]
fn formal_witnesses_execute_true_at_runtime() {
    assert!(witness_circuit_reachable_states());
    assert!(witness_emergency_handoff_non_vacuous());
    assert!(teamloom_formal::seat_handoff::witness_mutation_epoch());
    assert!(teamloom_formal::circuit::witness_patch_evidence());
    assert!(teamloom_formal::repository::witness_repository_inputs());
}

#[test]
fn c1_c2a_commit_before_error_trip_and_alternating_patches() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("state.sqlite");
    let shared = tmp.path().join("shared");
    let store = setup_roster(&db_path, &shared);

    let c0 = store
        .register_pr_circuit(
            101,
            Some("pm-header-01"),
            false,
            "builder-01",
            SHA_HEAD_1,
            SHA_BASE_1,
            DIFF_A,
            0,
            2,
            None,
            2,
            1_100,
        )
        .expect("register PR #101");
    assert!(store
        .record_pr_ci(101, SHA_HEAD_1, "success", 1_110)
        .is_err());
    assert!(store
        .record_pr_review(101, false, "verifier-01", &c0.patch_hash, "pass", 1_111)
        .is_err());
    store
        .sync_pr_head(101, SHA_HEAD_1, SHA_BASE_1, DIFF_A, 1_120)
        .expect("confirm repository head");
    assert_eq!(c0.status, "open");

    // First Hold on DIFF_A -> objection_count = 1.
    let r1 = store
        .record_pr_review(101, false, "verifier-01", &c0.patch_hash, "hold", 1_200)
        .expect("round 1 verifier hold");
    assert_eq!(r1.objection_count, 1);

    // Second reviewer holding the SAME review round does NOT double-increment!
    let r1b = store
        .record_pr_review(101, true, "delivery-01", &c0.patch_hash, "hold", 1_250)
        .expect("round 1 delivery hold");
    assert_eq!(r1b.objection_count, 1);

    // Push DIFF_B -> Hold -> objection_count = 2.
    let s2 = store
        .sync_pr_head(101, SHA_HEAD_2, SHA_BASE_1, DIFF_B, 1_300)
        .expect("sync DIFF_B");
    let r2 = store
        .record_pr_review(101, false, "verifier-01", &s2.patch_hash, "hold", 1_400)
        .expect("round 2 hold");
    assert_eq!(r2.objection_count, 2);
    assert_eq!(r2.status, "remediating");

    // Alternate back to DIFF_A (A -> B -> A) -> Hold -> MUST trip durable TrippedGateLoop (409)!
    let s3 = store
        .sync_pr_head(101, SHA_HEAD_3, SHA_BASE_1, DIFF_A, 1_500)
        .expect("sync alternating DIFF_A");
    let err = store
        .record_pr_review(101, false, "verifier-01", &s3.patch_hash, "hold", 1_600)
        .expect_err("3rd objection round must trip circuit breaker");
    assert_eq!(err.http_status_code(), 409);
    assert!(matches!(
        err,
        TeamLoomError::TrippedGateLoop {
            pr_number: 101,
            objection_count: 3,
            max_objections: 2
        }
    ));

    // Reopen SQLite from disk (simulating crash immediately after HTTP 409) -> TrippedGateLoop persisted!
    drop(store);
    let reopened =
        TeamLoomStore::open(&db_path, &shared, None).expect("reopen sqlite store after trip");
    let persisted = reopened
        .list_pr_circuits()
        .expect("list circuits")
        .into_iter()
        .find(|c| c.pr_number == 101)
        .expect("PR #101 row");
    assert_eq!(persisted.status, "tripped_gate_loop");
    assert_eq!(persisted.objection_count, 3);
}

#[test]
fn c4_i3_verbatim_patch_id_preserves_reviews_on_clean_rebase_and_detects_indent_shift() {
    let tmp = TempDir::new().expect("tempdir");
    let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));

    // Verify `git patch-id --verbatim` distinguishes Python indentation change (inside vs outside `if`)!
    let py_outside = b"diff --git a/app.py b/app.py\n--- a/app.py\n+++ b/app.py\n@@ -1,2 +1,3 @@\n if guard:\n     log()\n+delete_all()\n";
    let py_inside = b"diff --git a/app.py b/app.py\n--- a/app.py\n+++ b/app.py\n@@ -1,2 +1,3 @@\n if guard:\n     log()\n+    delete_all()\n";
    let (h_out, id_out) = compute_verbatim_patch_id(py_outside).expect("patch id outside");
    let (h_in, id_in) = compute_verbatim_patch_id(py_inside).expect("patch id inside");
    assert_ne!(
        h_out, h_in,
        "--verbatim must distinguish Python indentation"
    );
    assert_ne!(id_out, id_in);

    // Register PR #202, obtain green reviews + CI, then simulate 5 upstream base rebases with identical patch!
    let c0 = store
        .register_pr_circuit(
            202,
            Some("pm-header-01"),
            false,
            "builder-01",
            SHA_HEAD_1,
            SHA_BASE_1,
            DIFF_A,
            0,
            2,
            None,
            2,
            1_000,
        )
        .expect("register PR #202");
    store
        .sync_pr_head(202, SHA_HEAD_1, SHA_BASE_1, DIFF_A, 1_010)
        .expect("confirm repository head");
    store
        .record_pr_ci(202, SHA_HEAD_1, "success", 1_050)
        .expect("ci green");
    store
        .record_pr_review(202, false, "verifier-01", &c0.patch_hash, "pass", 1_060)
        .expect("verifier pass");
    store
        .record_pr_review(202, true, "delivery-01", &c0.patch_hash, "pass", 1_070)
        .expect("delivery pass");

    for step in 1..=5u32 {
        let next_head = format!("bbbb{:036x}", step);
        let next_base = format!("cccc{:036x}", step);
        let synced = store
            .sync_pr_head(202, &next_head, &next_base, DIFF_A, 1_100 + u64::from(step))
            .expect("clean base sync");
        assert_eq!(synced.ci_state, "pending", "CI must reset on new commit");
        assert_eq!(
            synced.verifier_verdict, "pass",
            "verifier PASS preserved across base sync"
        );
        assert_eq!(
            synced.delivery_verdict, "pass",
            "delivery PASS preserved across base sync"
        );
        assert_eq!(
            synced.objection_count, 0,
            "clean base sync never burns objection budget"
        );
    }

    let stats = store.status_snapshot(1_200).expect("retro").retro.overall;
    assert_eq!((stats.preserved, stats.syncs), (5, 5));
    assert_eq!((stats.merged, stats.four_eye_pass, stats.timed), (0, 0, 0));
    store
        .sync_pr_head(202, SHA_HEAD_3, SHA_BASE_1, DIFF_B, 1_500)
        .expect("changed patch");
    let changed = store.status_snapshot(1_600).expect("retro").retro.overall;
    assert_eq!((changed.preserved, changed.syncs), (5, 6));

    // Stale CI for old SHA_HEAD_1 is rejected and never moves head_sha (N2).
    let stale_err = store
        .record_pr_ci(202, SHA_HEAD_1, "success", 2_000)
        .expect_err("stale head CI rejected");
    assert!(matches!(
        stale_err,
        TeamLoomError::CircuitViolation(CircuitError::StaleCommitTarget)
    ));
}

#[test]
fn c5_c6_c8_t11_t12_judge_residuals_four_eye_merge_recheck_and_out_of_band_merge() {
    let tmp = TempDir::new().expect("tempdir");
    let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));

    // Register PR #303 with max_objections = 1.
    let c0 = store
        .register_pr_circuit(
            303,
            Some("pm-header-01"),
            false,
            "builder-01",
            SHA_HEAD_1,
            SHA_BASE_1,
            DIFF_A,
            0,
            1,
            None,
            2,
            1_000,
        )
        .expect("register #303");
    store
        .sync_pr_head(303, SHA_HEAD_1, SHA_BASE_1, DIFF_A, 1_010)
        .expect("confirm repository head");

    // Non-judge pm-header cannot grant round or accept residuals (C2b/C2c).
    let unauth = store
        .judge_grant_next_round(303, Some("pm-header-01"), false, "Trying self grant", 1_050)
        .expect_err("pm-header is not Judge");
    assert_eq!(unauth.http_status_code(), 403);

    // Hold #1 on DIFF_A -> Remediating.
    store
        .record_pr_review(303, false, "verifier-01", &c0.patch_hash, "hold", 1_100)
        .expect("hold 1");

    // Anti-shopping (C8): cannot swap verifier-01 to verifier-02 while gate is Hold on DIFF_A!
    let shop_err = store
        .record_pr_review(303, false, "verifier-02", &c0.patch_hash, "pass", 1_150)
        .expect_err("reviewer shopping on Hold must fail");
    assert!(matches!(
        shop_err,
        TeamLoomError::CircuitViolation(CircuitError::ReviewerReassignmentOnHold)
    ));

    // Push DIFF_B -> Hold #2 -> trips TrippedGateLoop!
    let s2 = store
        .sync_pr_head(303, SHA_HEAD_2, SHA_BASE_1, DIFF_B, 1_200)
        .expect("sync DIFF_B");
    let _ = store
        .record_pr_review(303, false, "verifier-01", &s2.patch_hash, "hold", 1_250)
        .expect_err("trips at round 2 > 1");

    // Judge single-round grant covers round 2 ONLY; pushing DIFF_A and getting Hold #3 trips again (C5)!
    store
        .judge_grant_next_round(
            303,
            Some("pm-pair-01"),
            false,
            "Granting one focused remediation round",
            1_300,
        )
        .expect("judge grant 1");
    let s3 = store
        .sync_pr_head(303, SHA_HEAD_3, SHA_BASE_1, DIFF_A, 1_350)
        .expect("sync round 3");
    let _ = store
        .record_pr_review(303, false, "verifier-01", &s3.patch_hash, "hold", 1_400)
        .expect_err("C5: next round hold must trip again");

    // Judge `accept_residuals` waives verifier Hold for s3.patch_hash ONLY, never CI or delivery!
    store
        .judge_accept_residuals(
            303,
            Some("pm-pair-01"),
            false,
            &s3.patch_hash,
            "Residual nit accepted for sprint cut",
            1_450,
        )
        .expect("accept residuals");

    // Merge permit STILL refused while CI or delivery is not green!
    assert!(store
        .request_merge_permit(303, Some("pm-header-01"), false, 1_460)
        .is_err());

    store
        .record_pr_ci(303, SHA_HEAD_3, "success", 1_470)
        .expect("ci green");
    store
        .record_pr_review(303, true, "delivery-01", &s3.patch_hash, "pass", 1_480)
        .expect("delivery pass");

    // Contract #6: Promote delivery-01 into pm-header! Now delivery-01 tries to merge on its OWN earlier PASS -> REFUSED!
    store
        .handoff_pm_role(
            true,
            Some("pm-header-01"),
            false,
            "pm-header-01",
            "delivery-01",
            1_500,
        )
        .expect("handoff header to delivery-01");
    let self_merge_err = store
        .request_merge_permit(303, Some("delivery-01"), false, 1_510)
        .expect_err("promoted reviewer must not merge own PASS");
    assert_eq!(self_merge_err.http_status_code(), 403);

    assert!(store.request_merge_permit(303, None, true, 1511).is_err());
    // Rotating the header does not restore a former reviewer’s role.
    store
        .handoff_pm_role(
            true,
            Some("delivery-01"),
            false,
            "delivery-01",
            "pm-candidate-02",
            1_520,
        )
        .expect("handoff header to clean candidate");
    assert!(store
        .request_merge_permit(303, Some("pm-candidate-02"), false, 1_521)
        .is_err());
    store
        .upsert_seat(
            "delivery-01",
            "delivery-reviewer",
            "host-b",
            "claude",
            None,
            None,
            None,
            "active",
            None,
            None,
            None,
            1_522,
        )
        .expect("restore independent delivery role");
    store
        .record_pr_review(303, true, "delivery-01", &s3.patch_hash, "pass", 1_523)
        .expect("independently confirm delivery");
    store
        .request_merge_permit(303, Some("pm-candidate-02"), false, 1_530)
        .expect("clean header merge permit succeeds");

    let merged = store
        .observe_pr_merge(303, SHA_HEAD_3, SHA_MERGE, 1_540)
        .expect("observe conforming merge");
    assert_eq!(merged.status, "merged");
    assert_eq!(merged.merge_conformity.as_deref(), Some("conforming"));

    // Register PR #304 and observe an out-of-band repository merge (no reviews yet) -> recorded as `out_of_band` (T11)!
    store
        .register_pr_circuit(
            304,
            Some("pm-candidate-02"),
            false,
            "builder-01",
            SHA_HEAD_1,
            SHA_BASE_1,
            DIFF_B,
            0,
            2,
            None,
            2,
            1_600,
        )
        .expect("register #304");
    let oob = store
        .observe_pr_merge(304, SHA_HEAD_1, SHA_MERGE, 1_610)
        .expect("out-of-band merge must still record truth");
    assert_eq!(oob.status, "merged");
    assert_eq!(oob.merge_conformity.as_deref(), Some("out_of_band"));
}

#[test]
fn c16_c18_n3_n4_emergency_handoff_quota_expiry_and_credential_binding() {
    let tmp = TempDir::new().expect("tempdir");
    let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));

    // Per-seat credential spoofing blocked (T5/T7).
    let caller = store
        .authenticate_token("tok-builder-01")
        .expect("authenticate builder");
    assert!(store
        .verify_caller_claims(&caller, 1, teamloom_formal::circuit::ActorRole::PmHeader)
        .is_err());

    // While pm-header-01 is healthy, pm-pair-01 CANNOT initiate a header handoff!
    let premature = store
        .handoff_pm_role(
            true,
            Some("pm-pair-01"),
            false,
            "pm-header-01",
            "pm-candidate-02",
            1_500,
        )
        .expect_err("peer cannot evict healthy header");
    assert_eq!(premature.http_status_code(), 403);

    // Put pm-header-01 into quota_cooldown until t = 5_000.
    store
        .upsert_seat(
            "pm-header-01",
            "pm-header",
            "host-a",
            "agy",
            None,
            None,
            None,
            "quota_cooldown",
            Some("5000"),
            None,
            None,
            2_000,
        )
        .expect("mark header quota cooldown");

    // N3: pm-pair-01 STILL cannot hand pm-header to itself!
    let self_take = store
        .handoff_pm_role(
            true,
            Some("pm-pair-01"),
            false,
            "pm-header-01",
            "pm-pair-01",
            2_100,
        )
        .expect_err("pm-pair cannot self-promote to pm-header");
    assert!(matches!(
        self_take,
        TeamLoomError::SeatViolation(SeatError::UnauthorizedHandoffInitiator)
    ));

    // N4: Cannot hand off to a target with unparseable quota timestamp!
    store
        .upsert_seat(
            "bad-quota-seat",
            "builder",
            "host-a",
            "codex",
            None,
            None,
            None,
            "quota_cooldown",
            Some("not-a-timestamp"),
            None,
            None,
            2_100,
        )
        .expect("insert bad-quota-seat");
    let bad_q = store
        .handoff_pm_role(
            true,
            Some("pm-pair-01"),
            false,
            "pm-header-01",
            "bad-quota-seat",
            2_200,
        )
        .expect_err("unparseable cooldown must block handoff");
    assert!(matches!(
        bad_q,
        TeamLoomError::SeatViolation(SeatError::UnparseableOrMissingCooldownEnd)
    ));

    // Emergency handoff by pm-pair-01 to third seat pm-candidate-02 succeeds and bumps epoch to 2!
    let ep = store
        .handoff_pm_role(
            true,
            Some("pm-pair-01"),
            false,
            "pm-header-01",
            "pm-candidate-02",
            2_300,
        )
        .expect("emergency handoff succeeds");
    assert_eq!(ep, 2);

    // C16b: Former header attempting to reclaim pm-header with stale epoch 1 is rejected!
    let stale_reclaim = store
        .upsert_seat(
            "pm-header-01",
            "pm-header",
            "host-a",
            "agy",
            None,
            None,
            None,
            "active",
            None,
            Some(1),
            None,
            6_000,
        )
        .expect_err("stale epoch reclaim rejected");
    assert!(matches!(
        stale_reclaim,
        TeamLoomError::SeatViolation(SeatError::SecondActivePmHeader | SeatError::StaleLeaderEpoch)
    ));

    // C18: Seat in quota_cooldown until 5_000 automatically normalizes to `idle` at t = 6_000!
    store
        .upsert_seat(
            "codex-worker",
            "builder",
            "host-a",
            "codex",
            None,
            None,
            None,
            "quota_cooldown",
            Some("5000"),
            None,
            None,
            2_500,
        )
        .expect("codex cooldown");
    let before_exp = store
        .list_seats(4_000)
        .expect("seats at 4000")
        .into_iter()
        .find(|s| s.team_name == "codex-worker")
        .expect("codex-worker");
    assert_eq!(before_exp.state, "quota_cooldown");
    let after_exp = store
        .list_seats(6_000)
        .expect("seats at 6000")
        .into_iter()
        .find(|s| s.team_name == "codex-worker")
        .expect("codex-worker");
    assert_eq!(after_exp.state, "idle");

    // LAW-02 reviewer route fallback.
    assert_eq!(
        store.route_reviewer(true, false, false).expect("route"),
        ReviewerRoute::ClaudeFallback
    );
}

#[test]
fn c9_c15_n1_n5_n7_i12_duplex_a2a_guards_leases_and_role_seat_settlement() {
    let tmp = TempDir::new().expect("tempdir");
    let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));

    // C14: CLI flag & dot-traversal identifiers rejected!
    assert!(validate_identifier("id", "--dangerously-flag").is_err());
    assert!(validate_identifier("id", "-rf").is_err());
    assert!(validate_identifier("id", "foo..bar").is_err());
    assert!(build_wake_notice("builder-01", "--bad", "msg-1").is_err());

    // C11 / N6 / N7: Secret patterns, CJK text, and terminal escape characters blocked!
    for bad_body in [
        "Contains 1Password secret op://vault/item/field",
        "Contains GitHub token ghp_1234567890abcdefghijklmnopqrstuv",
        "Contains OpenAI secret sk-abcdefghijklmnopqrstuvwxyz123456",
        "Contains Chinese text 你好世界 in autonomous A2A",
        "Contains ANSI escape \u{001b}[200~ paste injection",
    ] {
        let err = store
            .send_a2a(
                SendA2aRequest {
                    from_team: "pm-header-01".to_string(),
                    to_team: Some("builder-01".to_string()),
                    to_role_seat: None,
                    kind: "dispatch".to_string(),
                    in_reply_to: None,
                    idempotency_key: None,
                    subject: "Clean English subject".to_string(),
                    body_en: bad_body.to_string(),
                    attachments: Vec::new(),
                    ttl_ms: 60_000,
                    request_wake: false,
                },
                1_000,
            )
            .expect_err("security guard must reject bad body");
        assert_eq!(err.http_status_code(), 422);
    }

    // C15: Shared artifact immutability enforced.
    let att = store
        .put_shared_artifact("specs/plan.json", br#"{"v":1}"#)
        .expect("put artifact");
    assert!(store
        .put_shared_artifact("specs/plan.json", br#"{"v":2}"#)
        .is_err());

    // C9a & C9b: Sender-scoped idempotency deduplicates identical payload, rejects mismatch, allows other sender!
    let req1 = SendA2aRequest {
        from_team: "pm-header-01".to_string(),
        to_team: Some("builder-01".to_string()),
        to_role_seat: None,
        kind: "dispatch".to_string(),
        in_reply_to: None,
        idempotency_key: Some("key-01".to_string()),
        subject: "Build feature package".to_string(),
        body_en: "Deliver whole module with unit tests.".to_string(),
        attachments: vec![AttachmentRef {
            name: "plan".to_string(),
            schema: "teamloom.plan/v1".to_string(),
            rel_path: att.rel_path.clone(),
            sha256: att.sha256.clone(),
            bytes: att.bytes,
        }],
        ttl_ms: 60_000,
        request_wake: true,
    };
    let m1 = store.send_a2a(req1.clone(), 1_000).expect("send m1");
    let m1_dup = store.send_a2a(req1.clone(), 1_010).expect("dedup m1");
    assert_eq!(m1.msg_id, m1_dup.msg_id);

    let mut req_conflict = req1.clone();
    req_conflict.body_en = "Mutated payload under same idempotency key.".to_string();
    assert_eq!(
        store
            .send_a2a(req_conflict, 1_020)
            .expect_err("C9a conflict")
            .http_status_code(),
        409
    );

    let mut req_other_sender = req1;
    req_other_sender.from_team = "pm-pair-01".to_string();
    let m_other = store
        .send_a2a(req_other_sender, 1_030)
        .expect("C9b distinct sender same key");
    assert_ne!(m1.msg_id, m_other.msg_id);

    // C12: Crash-safe visibility lease — leased unread message is hidden during lease, then reappears!
    let leased = store
        .pull_inbox("builder-01", true, Some(500), 10, 1_100)
        .expect("pull with lease");
    assert_eq!(leased.len(), 2);
    let hidden = store
        .pull_inbox("builder-01", true, None, 10, 1_300)
        .expect("hidden during lease");
    assert!(hidden.is_empty());
    let reappeared = store
        .pull_inbox("builder-01", true, None, 10, 1_700)
        .expect("reappears after lease expiry");
    assert_eq!(reappeared.len(), 2);

    // I12 & N1: Pure Ack or non-recipient reply CANNOT settle a `dispatch`!
    assert!(store.ack_a2a(&m1.msg_id, "builder-01", 1_800).is_err());
    store
        .send_a2a(
            SendA2aRequest {
                from_team: "builder-01".to_string(),
                to_team: Some("pm-header-01".to_string()),
                to_role_seat: None,
                kind: "progress".to_string(),
                in_reply_to: Some(m1.msg_id.clone()),
                idempotency_key: None,
                subject: "Halfway progress".to_string(),
                body_en: "Tests running.".to_string(),
                attachments: Vec::new(),
                ttl_ms: 60_000,
                request_wake: false,
            },
            1_850,
        )
        .expect("progress reply");
    assert_eq!(
        store
            .pull_inbox("builder-01", true, None, 10, 1_860)
            .expect("still unsettled")
            .len(),
        2
    );

    // `result` reply from addressee builder-01 settles m1!
    store
        .send_a2a(
            SendA2aRequest {
                from_team: "builder-01".to_string(),
                to_team: Some("pm-header-01".to_string()),
                to_role_seat: None,
                kind: "result".to_string(),
                in_reply_to: Some(m1.msg_id.clone()),
                idempotency_key: None,
                subject: "Completed package".to_string(),
                body_en: "All tests green and PR opened.".to_string(),
                attachments: Vec::new(),
                ttl_ms: 60_000,
                request_wake: false,
            },
            1_900,
        )
        .expect("result settles dispatch");
    assert_eq!(
        store
            .pull_inbox("builder-01", true, None, 10, 1_910)
            .expect("m1 settled")
            .len(),
        1
    );

    // N5 + N1: Role-seat addressed mail (`to_role_seat = "pm-header"`) follows handoff WITHOUT changing envelope_sha256!
    let role_mail = store
        .send_a2a(
            SendA2aRequest {
                from_team: "builder-01".to_string(),
                to_team: None,
                to_role_seat: Some("pm-header".to_string()),
                kind: "question".to_string(),
                in_reply_to: None,
                idempotency_key: None,
                subject: "Clarify API contract".to_string(),
                body_en: "Should endpoint return 200 or 201?".to_string(),
                attachments: Vec::new(),
                ttl_ms: 60_000,
                request_wake: false,
            },
            2_000,
        )
        .expect("send role-seat mail");
    store
        .handoff_pm_role(
            true,
            Some("pm-header-01"),
            false,
            "pm-header-01",
            "pm-candidate-02",
            2_100,
        )
        .expect("handoff pm-header");
    assert!(
        store
            .ack_a2a(&role_mail.msg_id, "pm-header-01", 2_200)
            .is_err(),
        "outgoing header can no longer settle pm-header seat mail"
    );
    let settled_role_mail = store
        .ack_a2a(&role_mail.msg_id, "pm-candidate-02", 2_210)
        .expect("incoming pm-header settles seat mail");
    assert_eq!(settled_role_mail.envelope_sha256, role_mail.envelope_sha256);
}

#[test]
fn t10_i1_i2_durable_early_signals_single_use_keys_replay_journal_and_cli_commands() {
    let tmp = TempDir::new().expect("tempdir");
    let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));

    store
        .create_durable_task("run-01", "pm-header-01", 2, 1_000)
        .expect("create durable task");

    // I1: Early signal arrives BEFORE park!
    let (out1, _) = store
        .deliver_durable_signal(
            "run-01",
            "lane_done",
            "api",
            &serde_json::json!({"pr": 12}),
            1_050,
        )
        .expect("early signal");
    assert_eq!(out1, SignalDeliveryOutcome::Delivered);

    // Duplicate identical signal -> Duplicate; conflicting payload -> ConflictPayloadMismatch (I2).
    let (dup, _) = store
        .deliver_durable_signal(
            "run-01",
            "lane_done",
            "api",
            &serde_json::json!({"pr": 12}),
            1_060,
        )
        .expect("dup signal");
    assert_eq!(dup, SignalDeliveryOutcome::Duplicate);
    let (conf, _) = store
        .deliver_durable_signal(
            "run-01",
            "lane_done",
            "api",
            &serde_json::json!({"pr": 99}),
            1_070,
        )
        .expect("conflicting signal");
    assert_eq!(conf, SignalDeliveryOutcome::ConflictPayloadMismatch);

    // Parking on `("lane_done", "api")` wakes immediately via `early_signal` and consumes the slot!
    let woke = store
        .park_durable_task(
            "run-01",
            WaitPolicy::Any,
            vec![("lane_done".to_string(), "api".to_string())],
            None,
            1_100,
        )
        .expect("early signal wake");
    assert_eq!(woke.status, "runnable");
    assert_eq!(woke.last_wake_kind, "early_signal");

    // Single-use signal key: re-parking on consumed key `("lane_done", "api")` is rejected!
    assert!(store
        .park_durable_task(
            "run-01",
            WaitPolicy::Any,
            vec![("lane_done".to_string(), "api".to_string())],
            None,
            1_150,
        )
        .is_err());

    // `dynamic_teamwork` + replay journal (`durable_step`) skips re-execution on replay and rejects divergence.
    let plan = DynamicTeamworkPlan {
        run_id: "map-reduce-01".to_string(),
        scope: "SPRINT-01".to_string(),
        pm_header_team: "pm-header-01".to_string(),
        lanes: vec![TeamworkLaneSpec {
            lane_id: "lane-a".to_string(),
            target_team: "builder-01".to_string(),
            subject: "Deliver lane A".to_string(),
            brief_en: "Implement and test lane A.".to_string(),
        }],
        deadline_ms: Some(90_000),
    };
    let (msgs_first, task_sleeping) =
        dynamic_teamwork(&store, &plan, 2_000).expect("first dynamic_teamwork");
    assert_eq!(task_sleeping.status, "sleeping");

    //Deliver completion signal -> wakes run to `runnable`!
    let (sig_out, woke_run) = store
        .deliver_durable_signal(
            "map-reduce-01",
            "lane_done",
            "lane-a",
            &serde_json::json!({"ok": true}),
            2_500,
        )
        .expect("deliver lane-a signal");
    assert_eq!(sig_out, SignalDeliveryOutcome::Delivered);
    assert_eq!(woke_run.expect("task").status, "runnable");

    // Replay `durable_step` with identical args returns cached `msg_id` without invoking callback;
    // divergent args fail with 409 Conflict!
    let mut called = false;
    let cached_id: String = durable_step(
        &store,
        "map-reduce-01",
        "dispatch.lane-a",
        &serde_json::json!({
            "lane_id": "lane-a",
            "target_team": "builder-01",
            "subject": "Deliver lane A",
        }),
        2_600,
        || {
            called = true;
            Ok("should-not-run".to_string())
        },
    )
    .expect("cached journal hit");
    assert!(!called);
    assert_eq!(cached_id, msgs_first[0]);

    let div_err = durable_step(
        &store,
        "map-reduce-01",
        "dispatch.lane-a",
        &serde_json::json!({ "divergent": true }),
        2_610,
        || Ok("bad".to_string()),
    )
    .expect_err("divergent journal args rejected");
    assert_eq!(div_err.http_status_code(), 409);

    // Heterogeneous CLI command builder checks.
    for client in [
        ClientKind::Claude,
        ClientKind::Agy,
        ClientKind::Codex,
        ClientKind::CodexTest,
        ClientKind::CodexCloud,
    ] {
        let cmd = build_cli_launch_command(&DaemonLaunchSpec {
            team_name: "builder-01".to_string(),
            host_name: "worker-01".to_string(),
            transport: HostTransport::Local,
            multiplexer: MultiplexerKind::Tern,
            client,
            worktree_dir: "/tmp/worktree-01".to_string(),
            session_id: Some("sess-001".to_string()),
            cloud_env: Some("env-01".to_string()),
        })
        .expect("build launch cmd");
        assert!(cmd.contains("/tmp/worktree-01"));
        if client == ClientKind::Claude {
            assert!(cmd.contains("--model claude-opus-5-6 "));
        }
    }

    // Check `pm_scrum` cycle report.
    let rep = pm_scrum(&store, "SPRINT-01", "pm-header-01", 3_000).expect("pm_scrum");
    assert_eq!(rep.scope, "SPRINT-01");
}

#[test]
fn random_history_reference_oracle_fuzz_200_traces() {
    // Independent fact-based reference oracle checking 200 deterministic PR circuit histories.
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for trace_idx in 0..200u32 {
        let tmp = TempDir::new().expect("tempdir");
        let store = setup_roster(&tmp.path().join("s.sqlite"), &tmp.path().join("sh"));
        let pr = 1_000 + trace_idx;
        let max_obj = 2u32;

        let mut cur_head = format!("aaaa{:036x}", 1u32);
        let mut cur_base = format!("bbbb{:036x}", 1u32);
        let mut cur_diff_idx = 0usize;
        let diffs: [&[u8]; 3] = [
            DIFF_A,
            DIFF_B,
            b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-1\n+99\n",
        ];

        let proposed = store
            .register_pr_circuit(
                pr,
                Some("pm-header-01"),
                false,
                "builder-01",
                &cur_head,
                &cur_base,
                diffs[cur_diff_idx],
                0,
                max_obj,
                None,
                2,
                1_000,
            )
            .expect("init");
        let mut rec = store
            .sync_pr_head(pr, &cur_head, &cur_base, diffs[cur_diff_idx], 1_000)
            .expect("sync");
        assert_eq!(rec.patch_hash, proposed.patch_hash);

        // A future term must not change the initial CI state, even with a valid head.
        let future = store.with_expected_epoch(2 + u64::from(trace_idx));
        assert!(matches!(
            future.record_pr_ci(pr, &cur_head, "success", 1_001),
            Err(TeamLoomError::SeatViolation(SeatError::StaleLeaderEpoch))
        ));
        assert_eq!(store.list_pr_circuits().expect("circuits")[0], rec);
        let store = store.with_expected_epoch(1);
        let mut oracle_objections = 0u32;
        let mut oracle_round_obj = false;
        let mut oracle_grant: Option<u32> = None;
        let mut oracle_tripped = false;
        let mut oracle_ci_green = false;
        let mut oracle_ver_pass = false;
        let mut oracle_del_pass = false;

        for step_no in 0..25u64 {
            let op = next_u64() % 6;
            let now = 2_000 + step_no * 10;
            match op {
                0 => {
                    // Clean base sync (same diff, new head & base) -> preserves reviews, resets CI!
                    cur_head = format!("aaaa{:036x}", step_no + 2);
                    cur_base = format!("bbbb{:036x}", step_no + 2);
                    let _ = store
                        .sync_pr_head(pr, &cur_head, &cur_base, diffs[cur_diff_idx], now)
                        .expect("base sync");
                    oracle_ci_green = false;
                }
                1 => {
                    // New patch push -> resets reviews AND clears round_has_objection!
                    let next_diff = ((cur_diff_idx + 1) + (next_u64() as usize % 2)) % 3;
                    cur_diff_idx = next_diff;
                    cur_head = format!("dddd{:036x}", step_no + 2);
                    let _ = store
                        .sync_pr_head(pr, &cur_head, &cur_base, diffs[cur_diff_idx], now)
                        .expect("new patch sync");
                    oracle_ci_green = false;
                    oracle_ver_pass = false;
                    oracle_del_pass = false;
                    oracle_round_obj = false;
                }
                2 => {
                    let _ = store
                        .record_pr_ci(pr, &cur_head, "success", now)
                        .expect("ci");
                    oracle_ci_green = true;
                }
                3 => {
                    // Verifier Hold or Pass.
                    let hold = (next_u64() % 2) == 0;
                    if hold {
                        if !oracle_round_obj {
                            oracle_objections += 1;
                            oracle_round_obj = true;
                        }
                        let should_trip_now = !oracle_tripped
                            && oracle_objections > max_obj
                            && oracle_grant != Some(oracle_objections);
                        let res = store.record_pr_review(
                            pr,
                            false,
                            "verifier-01",
                            &rec.patch_hash,
                            "hold",
                            now,
                        );
                        if should_trip_now {
                            assert!(res.is_err(), "oracle predicted trip");
                            oracle_tripped = true;
                        } else {
                            let _ = res.expect("hold without fresh trip");
                            oracle_tripped = oracle_tripped
                                || (oracle_objections > max_obj
                                    && oracle_grant != Some(oracle_objections));
                        }
                        oracle_ver_pass = false;
                    } else if rec.verifier_verdict != "hold" {
                        let _ = store
                            .record_pr_review(
                                pr,
                                false,
                                "verifier-01",
                                &rec.patch_hash,
                                "pass",
                                now,
                            )
                            .expect("ver pass");
                        oracle_ver_pass = true;
                    }
                }
                4 => {
                    if rec.delivery_verdict != "hold" {
                        let _ = store
                            .record_pr_review(pr, true, "delivery-01", &rec.patch_hash, "pass", now)
                            .expect("del pass");
                        oracle_del_pass = true;
                    }
                }
                _ => {
                    if oracle_tripped && rec.judge_grants_used < 2 {
                        let _ = store
                            .judge_grant_next_round(
                                pr,
                                Some("pm-pair-01"),
                                false,
                                "Oracle grant",
                                now,
                            )
                            .expect("grant");
                        oracle_grant = Some(oracle_objections);
                        oracle_tripped = false;
                    }
                }
            }

            let live = store
                .list_pr_circuits()
                .expect("list")
                .into_iter()
                .find(|c| c.pr_number == pr)
                .expect("found");
            rec = live.clone();
            assert_eq!(live.objection_count, oracle_objections);
            assert_eq!(live.status == "tripped_gate_loop", oracle_tripped);
            let permit = store.check_merge_readiness(pr, Some("pm-header-01"), false, now + 1);
            let oracle_can_merge =
                !oracle_tripped && oracle_ci_green && oracle_ver_pass && oracle_del_pass;
            assert_eq!(permit.is_ok(), oracle_can_merge);
        }
    }
}

#[test]
fn pinned_resource_oracle_survives_sparse_updates_and_database_reopen() {
    use teamloom_symphony::KanbanCard;
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("pins.sqlite");
    let shared = tmp.path().join("sh");
    let mut store = setup_roster(&db, &shared);
    let states = [
        "active", "done", "review", "blocked", "todo", "canceled", "backlog",
    ];
    for step in 0..200_u64 {
        let state = states[(step * 11 % 7) as usize];
        let mut card: KanbanCard = serde_json::from_value(serde_json::json!({
            "state":state,"card_id":"resources","title":"Keep inputs"
        }))
        .expect("card");
        if step == 0 {
            card.pinned_resources.push("builds/job".into());
        }
        store
            .apply_kanban_sprint("wave", Some(step), vec![card], "pm-header-01", 2_000 + step)
            .expect("save");
        if step % 23 == 0 {
            drop(store);
            store = TeamLoomStore::open(&db, &shared, None).expect("reopen");
        }
        assert_eq!(
            store.check_cleanable("builds/job/data").is_ok(),
            matches!(state, "done" | "canceled")
        );
    }
    drop(store);
    rusqlite::Connection::open(&db)
        .expect("db")
        .execute("UPDATE kanban_sprints SET sprint_json='{}'", [])
        .expect("damage snapshot");
    let store = TeamLoomStore::open(&db, &shared, None).expect("open");
    assert!(store.check_cleanable("builds").is_err());
}

#[test]
fn board_peer_oracle_and_archive_recovery() {
    use std::net::Ipv4Addr;
    use teamloom_formal::kanban_cas::{
        allow_board_read, witness_board_boundaries, BoardPeer, KanbanCasError,
    };
    assert!(witness_board_boundaries());
    for prefix in 0..=u16::MAX {
        let [a, b] = prefix.to_be_bytes();
        let ip = Ipv4Addr::new(a, b, 0, 1);
        assert_eq!(
            allow_board_read(false, true, BoardPeer::V4(a, b)),
            ip.is_loopback() || ip.is_private()
        );
    }

    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("s.sqlite");
    let shared = tmp.path().join("sh");
    let store = setup_roster(&path, &shared);
    let scope = "past";
    let card = serde_json::from_value(serde_json::json!({
        "card_id":"a", "state":"done", "title":"Ready"
    }))
    .expect("card");
    let sprint = store
        .apply_kanban_sprint(scope, Some(0), vec![card], "pm-header-01", 10)
        .expect("create")
        .sprint;
    let run = |store: &TeamLoomStore, scope: &str| {
        store.upsert_teamwork_run(
            "work",
            scope,
            "map_reduce",
            "running",
            &serde_json::json!({}),
            11,
        )
    };
    run(&store, scope).expect("active run");
    assert!(store
        .bind_kanban_project("broken", &[scope.into(), "missing".into()], true, 12)
        .is_err());
    assert!(store
        .list_kanban_projects()
        .expect("rolled back")
        .is_empty());
    let project = store
        .bind_kanban_project("release", &[scope.into()], true, 13)
        .expect("freeze");
    drop(store);

    let store = TeamLoomStore::open(&path, &shared, None).expect("reopen");
    assert_eq!(store.list_kanban_projects().expect("persisted"), [project]);
    assert!(matches!(
        store.apply_kanban_sprint(scope, None, vec![], "operator", 14),
        Err(TeamLoomError::KanbanViolation(
            KanbanCasError::ProjectFrozen
        ))
    ));
    assert!(matches!(
        store.bind_kanban_project("other", &[scope.into()], false, 15),
        Err(TeamLoomError::KanbanViolation(
            KanbanCasError::ScopeAlreadyBound
        ))
    ));
    assert!(run(&store, scope).is_err());
    assert!(run(&store, "replacement").is_err());
    assert_eq!(store.list_kanban_sprints().expect("unchanged"), [sprint]);
}

#[test]
fn project_freeze_oracle_200_histories() {
    let tmp = TempDir::new().expect("tempdir");
    let store = TeamLoomStore::open_in_memory(tmp.path(), "op-token").expect("memory store");
    // Each independent timeline has a different freeze point and stale CAS pattern.
    for i in 0..200u64 {
        let scope = format!("sprint-{i}");
        let project = format!("project-{i}");
        let card = serde_json::from_value(serde_json::json!({
            "card_id":"a", "state":"active", "title":"Example"
        }))
        .expect("card");
        store
            .apply_kanban_sprint(&scope, Some(0), vec![card], "pm", 0)
            .expect("initial sprint");
        store
            .bind_kanban_project(&project, std::slice::from_ref(&scope), false, 1)
            .expect("bind");
        let freeze_at = (i * 7) % 11;
        let mut version = 1;
        for step in 0..12 {
            if step == freeze_at {
                store
                    .bind_kanban_project(&project, &[], true, step)
                    .expect("freeze");
            }
            let stale = (i + step) % 3 == 0;
            let result = store.apply_kanban_sprint(
                &scope,
                Some(if stale { 0 } else { version }),
                vec![],
                "pm",
                step,
            );
            assert_eq!(result.is_ok(), step < freeze_at && !stale);
            if let Ok(update) = result {
                version += 1;
                assert_eq!(update.sprint.version, version);
            }
        }
    }
}

#[test]
fn stale_handle_cannot_write_after_another_connection_hands_off_or_restarts() {
    let tmp = TempDir::new().expect("tempdir");
    let db = tmp.path().join("db.sqlite");
    let files = tmp.path().join("files");
    let original = setup_roster(&db, &files).with_expected_epoch(1);
    let current = TeamLoomStore::open(&db, &files, None).expect("other connection");
    let epoch = current
        .with_expected_epoch(1)
        .handoff_pm_role(true, None, true, "pm-header-01", "pm-candidate-02", 2_000)
        .expect("handoff");
    assert_eq!(epoch, 2);
    let before = current.status_snapshot(2_001).expect("snapshot");
    assert_eq!(
        original
            .put_shared_artifact("spec/a", b"old")
            .expect_err("stale upload")
            .http_status_code(),
        409
    );
    assert!(!files.join("spec/a").exists());
    assert_eq!(
        original
            .handoff_pm_role(true, None, true, "pm-candidate-02", "pm-header-01", 2_002)
            .expect_err("stale handback")
            .http_status_code(),
        409
    );
    assert_eq!(current.status_snapshot(2_002).expect("snapshot"), before);
    drop(current);
    drop(original);
    let fresh = TeamLoomStore::open(&db, &files, None).expect("reopen");
    assert_eq!(
        fresh
            .with_expected_epoch(1)
            .create_board_pairing_code(2_003)
            .expect_err("still stale")
            .http_status_code(),
        409
    );
    fresh
        .with_expected_epoch(epoch)
        .put_shared_artifact("spec/a", b"new")
        .expect("fresh upload");
    assert_eq!(
        fs::read(files.join("spec/a")).expect("read artifact"),
        b"new"
    );
}

#[test]
fn merge_attempt_is_unique_durable_and_bound_to_the_current_tip() {
    use teamloom_core::store::permit::MergeResult;
    let tmp = TempDir::new().expect("temp");
    let db = tmp.path().join("permits.sqlite");
    let shared = tmp.path().join("shared");
    let store = setup_roster(&db, &shared);
    let header = Some("pm-header-01");
    for pr in [501, 502, 503] {
        store
            .register_pr_circuit(
                pr,
                header,
                false,
                "builder-01",
                SHA_HEAD_1,
                SHA_BASE_1,
                DIFF_A,
                0,
                2,
                None,
                2,
                1000,
            )
            .expect("register");
        let sync = store
            .sync_pr_head(pr, SHA_HEAD_1, SHA_BASE_1, DIFF_A, 1010)
            .expect("sync");
        store
            .record_pr_ci(pr, SHA_HEAD_1, "success", 1020)
            .expect("ci");
        for (gate, reviewer) in [(false, "verifier-01"), (true, "delivery-01")] {
            store
                .record_pr_review(pr, gate, reviewer, &sync.patch_hash, "pass", 1030)
                .expect("review");
        }
    }
    let strict = store.clone().require_review_session(true);
    let patch = strict
        .list_pr_circuits()
        .expect("list")
        .into_iter()
        .find(|r| r.pr_number == 502)
        .expect("known")
        .patch_hash;
    let review = |sid| {
        strict.record_session_review(
            502,
            false,
            "verifier-01",
            &patch,
            "pass",
            Some(&"ab".repeat(32)),
            sid,
            1050,
        )
    };
    assert!(review(None).is_err());
    assert!(review(Some("current")).is_err());
    strict
        .upsert_seat(
            "verifier-01",
            "pr-verifier",
            "host-b",
            "claude",
            Some("current"),
            None,
            None,
            "active",
            None,
            None,
            None,
            1040,
        )
        .expect("bind seat");
    assert!(review(Some("expired")).is_err());
    review(Some("current")).expect("bound");
    assert!(strict
        .list_audit_events(0, 100)
        .expect("events")
        .iter()
        .any(|e| e.detail["session_id"] == "current" && e.detail["action"] == "record_pr_review"));
    let events = store.list_audit_events(0, 100).expect("before");
    assert!(store
        .check_merge_readiness(501, header, false, 1100)
        .is_ok());
    let _ = pm_scrum(&store, "sprint", "pm-header-01", 1100).expect("snapshot");
    assert_eq!(events, store.list_audit_events(0, 100).expect("after"));
    assert!(store
        .issue_merge_permit(501, Some(SHA_HEAD_2), header, false, 1101)
        .is_err());
    let id = store
        .issue_merge_permit(501, Some(SHA_HEAD_1), header, false, 1102)
        .expect("grant")
        .permit_id;
    drop(store);
    let store = TeamLoomStore::open(&db, &shared, None).expect("reopen");
    store
        .record_merge_result(501, SHA_HEAD_1, &id, MergeResult::Queued, 1103)
        .expect("queued");
    for pr in [501, 502] {
        assert!(matches!(
            store.request_merge_permit(pr, header, false, 1104),
            Err(TeamLoomError::Conflict(_))
        ));
    }
    assert!(store
        .abandon_pr_circuit(501, Some("pm-pair-01"), false, "pending", 1105)
        .is_err());
    store
        .record_merge_result(501, SHA_HEAD_1, &id, MergeResult::NotMerged, 1106)
        .expect("failed");
    let next = store
        .issue_merge_permit(501, None, header, false, 1107)
        .expect("new attempt")
        .permit_id;
    assert_ne!(next, id);
    assert!(store
        .record_merge_result(501, SHA_HEAD_1, &id, MergeResult::NotMerged, 1108)
        .is_err());
    let landed = store
        .observe_pr_merge(501, SHA_HEAD_1, SHA_MERGE, 1109)
        .expect("landed");
    assert_eq!(landed.merge_conformity.as_deref(), Some("conforming"));
    assert!(store
        .request_merge_permit(502, header, false, 1110)
        .is_err());
    let external = store
        .observe_pr_merge(503, SHA_HEAD_1, SHA_HEAD_3, 1111)
        .expect("observed");
    assert_eq!(external.merge_conformity.as_deref(), Some("out_of_band"));
    let stats = store.status_snapshot(1112).expect("retro").retro.overall;
    assert_eq!((stats.reviewed, stats.total_after_review_ms), (2, 160));
    assert_eq!((stats.merged, stats.conforming, stats.syncs), (2, 1, 0));
}

#[test]
fn t3_report_identity_survives_reopen_and_reappearing_patches() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("reports.sqlite");
    let shared = tmp.path().join("shared");
    let db = setup_roster(&path, &shared);
    db.register_pr_circuit(
        701,
        Some("pm-header-01"),
        false,
        "builder-01",
        SHA_HEAD_1,
        SHA_BASE_1,
        DIFF_A,
        0,
        2,
        None,
        2,
        1_100,
    )
    .expect("register");
    let a = db
        .sync_pr_head(701, SHA_HEAD_1, SHA_BASE_1, DIFF_A, 1_110)
        .expect("trusted sync");
    let approve = "aa".repeat(32);
    let object = "bb".repeat(32);
    let review = |db: &TeamLoomStore, patch: &str, who: &str, verdict: &str, report: &str| {
        db.record_pr_review_with_report(701, false, who, patch, verdict, Some(report), 1_200)
    };
    review(&db, &a.patch_hash, "verifier-01", "pass", &approve).expect("approval");
    review(&db, &a.patch_hash, "verifier-01", "hold", &object).expect("new objection");
    let accepted = db
        .judge_accept_residuals(
            701,
            Some("pm-pair-01"),
            false,
            &a.patch_hash,
            "Known limitation",
            1_300,
        )
        .expect("waived");
    assert_eq!(accepted.judge_grants_used, 0);
    let before = db.list_audit_events(0, 100).expect("events").len();
    drop(db);

    let db = TeamLoomStore::open(&path, &shared, None).expect("reopen");
    for (verdict, digest) in [("pass", &approve), ("hold", &object)] {
        let current = review(
            &db,
            &a.patch_hash,
            "verifier-01",
            verdict,
            &digest.to_uppercase(),
        )
        .expect("replay");
        assert_eq!(current, accepted);
    }
    assert!(review(&db, &a.patch_hash, "verifier-01", "pass", &object).is_err());
    assert!(review(&db, &a.patch_hash, "verifier-02", "hold", &object).is_err());
    assert!(db
        .record_pr_review(701, false, "verifier-01", &a.patch_hash, "pass", 1_305)
        .is_err());
    assert!(db
        .record_pr_review(701, false, "verifier-01", &a.patch_hash, "pending", 1_306)
        .is_err());
    assert_eq!(db.list_audit_events(0, 100).expect("events").len(), before);

    let another =
        review(&db, &a.patch_hash, "verifier-01", "hold", &"cc".repeat(32)).expect("fresh");
    assert_eq!(another.residual_accepted_patch_hash, None);
    assert_eq!(another.objection_count, 1);
    let b = db
        .sync_pr_head(701, SHA_HEAD_2, SHA_BASE_1, DIFF_B, 1_400)
        .expect("B");
    assert!(review(&db, &b.patch_hash, "verifier-01", "pass", &approve).is_err());
    let returned = db
        .sync_pr_head(701, SHA_HEAD_3, SHA_BASE_1, DIFF_A, 1_500)
        .expect("A again");
    assert_eq!(returned.verifier_team.as_deref(), Some("verifier-01"));
    assert_eq!(returned.verifier_verdict, "hold");
    assert_eq!(returned.objection_count, 2);
    assert!(returned.round_has_objection);
    assert!(review(&db, &a.patch_hash, "verifier-02", "pass", &"dd".repeat(32)).is_err());
    let fresh =
        review(&db, &a.patch_hash, "verifier-01", "pass", &"dd".repeat(32)).expect("correction");
    assert_eq!(fresh.verifier_verdict, "pass");
    assert_eq!(fresh.objection_count, 2);
}
