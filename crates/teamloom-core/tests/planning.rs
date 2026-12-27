//! Adversarial dependency, lease, quota and 64-lane launch projections.

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};
use teamloom_core::swarm::SwarmPlan;
use teamloom_core::TeamLoomStore;
use teamloom_formal::symphony::{SymphonyPhase, SymphonyStage};
use teamloom_symphony::{KanbanCard, SymphonyPoolSpec, SymphonyWorkItem, WorkflowPolicy};

struct Checkout(PathBuf);

impl Checkout {
    fn fresh() -> Self {
        Self(std::env::temp_dir().join(format!("schedule-{}", uuid::Uuid::new_v4())))
    }

    fn open(&self) -> TeamLoomStore {
        TeamLoomStore::open(
            &self.0.join("db"),
            &self.0.join("shared"),
            Some("test-operator"),
        )
        .expect("store")
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn roster(store: &TeamLoomStore) {
    store
        .upsert_seat(
            "builder",
            "builder",
            "local",
            "codex",
            None,
            None,
            None,
            "active",
            None,
            None,
            Some("test-builder"),
            1,
        )
        .expect("builder");
}

fn pool(store: &TeamLoomStore, used_ms: u64) {
    store
        .upsert_symphony_pool(&SymphonyPoolSpec {
            pool_num: 1,
            pool_id: "builders".into(),
            is_review_pool: false,
            budget_cap_ms: 100,
            used_ms,
        })
        .expect("pool");
}

fn issue(key: &str, deps: &[&str]) -> SymphonyWorkItem {
    SymphonyWorkItem {
        issue_id: key.into(),
        title: key.into(),
        is_pr_kind: false,
        linked_pr: None,
        stored_phase: SymphonyPhase::Prepare,
        stage: SymphonyStage::Backlog,
        builder_pool: 1,
        review_pool: 2,
        weight_points: 3,
        version: 1,
        holder_team: None,
        builder_actor_num: None,
        lease_expires_ms: None,
        claimed_at_ms: None,
        dependencies: deps.iter().map(|k| k.to_string()).collect(),
        accepted: false,
    }
}

fn card(state: &str, points: Option<u32>) -> KanbanCard {
    serde_json::from_value(json!({"card_id":"key","title":"Title","state":state,"points":points}))
        .expect("card")
}

#[test]
fn invalidated_upstream_cards_and_cycles_block_offers_and_claims() {
    let tmp = Checkout::fresh();
    let store = tmp.open();
    roster(&store);
    pool(&store, 0);
    let caps = WorkflowPolicy::default().formal_ceilings();
    let mut parent = issue("parent", &["history/key"]);
    parent.stage = SymphonyStage::Accepted;
    parent.accepted = true;
    let cycle = SymphonyWorkItem {
        issue_id: "cycle".into(),
        dependencies: vec!["cycle".into()],
        ..parent.clone()
    };
    for i in [
        &parent,
        &cycle,
        &issue("a", &["parent"]),
        &issue("b", &["cycle"]),
        &issue("c", &["missing"]),
    ] {
        store.upsert_symphony_issue(i, 1).expect("issue");
    }
    let preview = || store.status_snapshot(10).expect("schedule").schedule;
    let blocked = preview();
    assert!(blocked.next.is_none());
    assert_eq!(blocked.offers[0].blockers, ["dependency:parent:pending"]);
    assert_eq!(blocked.offers[1].blockers, ["dependency:cycle:pending"]);
    assert_eq!(blocked.offers[2].blockers, ["dependency:missing:missing"]);
    store
        .apply_kanban_sprint("history", None, vec![card("done", Some(3))], "pm", 1)
        .expect("card");
    store
        .apply_kanban_sprint("another", None, vec![card("review", None)], "pm", 2)
        .expect("card");
    let ready = preview();
    assert_eq!(ready.next.expect("a ready").issue_id, "a");
    assert_eq!(ready.trend[0].done_points, Some(3));
    assert_eq!(ready.trend[1].points, None);
    store
        .apply_kanban_sprint("history", Some(1), vec![card("canceled", Some(3))], "pm", 3)
        .expect("reversal");
    assert!(preview().next.is_none());
    assert!(store
        .claim_symphony_issue("a", "builder", caps, 100, 3)
        .is_err());
    assert_eq!(preview().trend[1].total, 0);
}

#[test]
fn timed_out_worker_holds_its_slot_and_budget_across_reopen_until_recovery() {
    let tmp = Checkout::fresh();
    let store = tmp.open();
    roster(&store);
    for key in ["a", "b"] {
        store
            .upsert_symphony_issue(&issue(key, &[]), 1)
            .expect("issue");
    }
    let caps = WorkflowPolicy::default().formal_ceilings();
    assert!(store
        .claim_symphony_issue("a", "builder", caps, 2, 10)
        .is_err());
    pool(&store, 50);
    store
        .claim_symphony_issue("a", "builder", caps, 2, 10)
        .expect("claim");
    assert_eq!(store.sweep_symphony_timeouts(12).expect("fence"), ["a"]);
    drop(store);
    let reopened = tmp.open();
    let scheduled = reopened.status_snapshot(60).expect("preview").schedule;
    assert_eq!(scheduled.pools[0].reserved, 1);
    assert_eq!(scheduled.pools[0].remaining_ms, 0);
    assert_eq!(scheduled.pools[0].running_ms, 50);
    assert!(scheduled.next.is_none());
    assert!(reopened
        .claim_symphony_issue("b", "builder", caps, 1, 60)
        .is_err());
    reopened
        .recover_symphony_issue("a", 3, true, 61)
        .expect("termination");
    let recovered = reopened.status_snapshot(62).expect("settled").schedule;
    assert_eq!(recovered.pools[0].reserved, 0);
    assert_eq!(recovered.pools[0].pool.used_ms, 101);
    assert!(recovered.next.is_none());
}

#[test]
fn offers_match_claims_over_200_generated_snapshots() {
    let tmp = Checkout::fresh();
    let caps = WorkflowPolicy::default().formal_ceilings();
    let mut seed = 0xa113_5678_u32;
    for t in 0..200 {
        let store =
            TeamLoomStore::open_in_memory(&tmp.0, "test-operator").expect("independent store");
        roster(&store);
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let used = u64::from(seed % 130);
        pool(&store, used);
        let mut parent = issue("origin", &[]);
        parent.accepted = seed & 1 != 0;
        if seed & 2 != 0 {
            parent.stage = SymphonyStage::Accepted;
        }
        store.upsert_symphony_issue(&parent, t).expect("origin");
        let mut item = issue("consumer", &["origin"]);
        if seed & 4 != 0 {
            item.stored_phase = SymphonyPhase::Review;
        }
        store.upsert_symphony_issue(&item, t).expect("consumer");
        let expected = used < 100 && seed & 7 == 3;
        let view = store.status_snapshot(t).expect("preview").schedule;
        let eligible = view
            .offers
            .iter()
            .any(|o| o.issue_id == "consumer" && o.blockers.is_empty());
        assert_eq!(eligible, expected, "sample {t}");
        assert_eq!(
            store
                .claim_symphony_issue("consumer", "builder", caps, 10, t)
                .is_ok(),
            expected,
            "sample {t}"
        );
    }
}

fn launch_lane(i: usize) -> Value {
    json!({"team":format!("worker-{i}"), "client":"codex-test", "worktree":"checkout",
        "target":{"kind":"local"},"brief_en":"Inspect this package."})
}

#[test]
fn bound_applies_per_host_and_dag_requires_an_acyclic_closed_graph() {
    let plan = |lanes: &[Value]| {
        serde_json::from_value::<SwarmPlan>(json!({"max_parallel":64,"lanes":lanes}))
            .expect("decode")
            .preview()
    };
    let mut lanes: Vec<_> = (0..64).map(launch_lane).collect();
    lanes[1]["needs"] = json!(["worker-63"]);
    lanes[0]["needs"] = json!(["worker-1", "worker-63"]);
    let graph = plan(&lanes).expect("full host");
    assert_eq!(graph.last().expect("reduce").depth, 2);
    lanes[5]["session_id"] = json!("same");
    lanes[6]["session_id"] = json!("same");
    assert!(plan(&lanes).is_err());
    lanes[6]["session_id"] = Value::Null;
    lanes.push(launch_lane(64));
    assert!(plan(&lanes).is_err());
    lanes[64]["target"] = json!({"kind":"ssh","target":"remote"});
    assert!(plan(&lanes).is_ok());
    lanes[63]["needs"] = json!(["worker-0"]);
    assert!(plan(&lanes).is_err());
    lanes[63]["needs"] = json!(["absent"]);
    assert!(plan(&lanes).is_err());
}

#[test]
fn heterogeneous_previews_keep_briefs_out_of_argv_and_reject_option_injection() {
    let mut lanes: Vec<_> = (0..6).map(launch_lane).collect();
    for (i, client) in [
        "codex",
        "codex-test",
        "agy",
        "claude",
        "codex-cloud",
        "codex-test-cloud",
    ]
    .iter()
    .enumerate()
    {
        lanes[i]["client"] = json!(client);
        lanes[i]["brief_en"] = json!("Quoted '$(sample)' stays inert.");
    }
    lanes[1]["target"] = json!({"kind":"ssh","target":"host-2"});
    lanes[1]["worktree"] = json!("/tmp/repo' quoted");
    lanes[2]["target"] =
        json!({"kind":"gce","instance":"dev-one","project":"example","zone":"demo-a"});
    lanes[4]["cloud_env"] = json!("example");
    lanes[5]["cloud_env"] = json!("alternate");
    let plan = |lanes: &[Value]| {
        serde_json::from_value::<SwarmPlan>(json!({"max_parallel":4,"lanes":lanes}))
            .expect("decode")
            .preview()
    };
    let commands = plan(&lanes).expect("commands");
    assert!(commands[3]
        .argv
        .windows(2)
        .any(|args| args == ["--model", "claude-opus-5-6"]));
    assert_eq!(&commands[4].argv[..3], ["codex", "--cloud", "exec"]);
    assert_eq!(
        &commands[5].argv,
        &["codex-test", "--cloud", "exec", "--env", "alternate", "-"]
    );
    assert_eq!(commands[2].argv[0], "gcloud");
    assert_eq!(commands[1].argv[0], "ssh");
    assert!(commands[1]
        .argv
        .last()
        .expect("remote command")
        .contains(r#"repo'\'' quoted"#));
    for cmd in &commands {
        assert!(!cmd.argv.join(" ").contains("$(sample)"));
        assert!(!cmd.argv.join(" ").contains("--dangerously"));
    }
    assert!(commands[0].argv.iter().any(|a| a == "--no-subagents"));
    lanes[1]["mode"] = json!("native");
    let native = plan(&lanes).expect("native remote");
    let remote = native[1].argv.last().expect("remote");
    assert!(!remote.contains("--no-subagents"));
    assert!(remote.contains("'--service-tier' 'default'"));
    lanes[1]["mode"] = json!("typo");
    assert!(serde_json::from_value::<SwarmPlan>(json!({"max_parallel":4,"lanes":lanes})).is_err());
    lanes[1]["mode"] = json!("independent");
    lanes[0]["session_id"] = json!("existing");
    lanes[1]["session_id"] = json!("second");
    let resumed = plan(&lanes).expect("resume");
    assert_eq!(
        resumed[0].argv,
        ["codex", "exec", "resume", "existing", "-"]
    );
    let remote = resumed[1].argv.last().expect("remote");
    assert!(remote.contains("'exec' 'resume' 'second' '-'"));
    assert!(!remote.contains("--service-tier") && !remote.contains("--no-subagents"));
    lanes[5]["cloud_env"] = Value::Null;
    assert!(plan(&lanes).is_err());
    lanes[5]["cloud_env"] = json!("alternate");
    lanes[1]["target"]["target"] = json!("-proxy");
    assert!(plan(&lanes).is_err());
}

#[test]
fn accepted_items_keep_all_builders_and_a_single_point_credit_across_restart() {
    let tmp = Checkout::fresh();
    let store = tmp.open();
    roster(&store);
    pool(&store, 0);
    for (name, role) in [
        ("second", "builder"),
        ("judge", "pr-verifier"),
        ("peer", "delivery-reviewer"),
    ] {
        store
            .upsert_seat(
                name,
                role,
                "local",
                "codex",
                None,
                None,
                None,
                "active",
                None,
                None,
                Some(&format!("key-{name}")),
                1,
            )
            .expect("seat");
    }
    store
        .upsert_symphony_pool(&SymphonyPoolSpec {
            pool_num: 2,
            pool_id: "reviewers".into(),
            is_review_pool: true,
            budget_cap_ms: 100,
            used_ms: 0,
        })
        .expect("review pool");
    let caps = WorkflowPolicy::default().formal_ceilings();
    let plan = issue("work", &[]);
    store.upsert_symphony_issue(&plan, 1).expect("plan");
    for (team, now) in [("builder", 2), ("second", 5)] {
        let (lease, _) = store
            .claim_symphony_issue("work", team, caps, 2, now)
            .expect("claim");
        store.upsert_symphony_issue(&plan, now).expect("replay");
        assert_eq!(store.get_symphony_issue("work").expect("lease"), lease);
        assert!(store
            .complete_symphony_phase_as("work", lease.version, "peer", 1, now)
            .is_err());
        assert!(store
            .complete_symphony_phase_as("work", lease.version, team, 1, now + 2)
            .is_err());
        store
            .complete_symphony_phase_as("work", lease.version, team, 1, now + 1)
            .expect("done");
    }
    drop(store);
    let store = tmp.open();
    for now in [10, 12] {
        for builder in ["builder", "second"] {
            assert!(store
                .claim_symphony_issue("work", builder, caps, 2, now)
                .is_err());
        }
        let (lease, phase) = store
            .claim_symphony_issue("work", "judge", caps, 2, now)
            .expect("judge");
        if phase == SymphonyPhase::Review {
            store
                .complete_symphony_phase_as("work", lease.version, "judge", 1, now + 1)
                .expect("review");
        } else {
            assert_eq!(phase, SymphonyPhase::Accept);
            assert!(store
                .accept_symphony_issue("work", lease.version, "peer", now)
                .is_err());
            assert!(store
                .accept_symphony_issue("work", lease.version, "judge", now + 2)
                .is_err());
            let (accepted, points) = store
                .accept_symphony_issue("work", lease.version, "judge", now + 1)
                .expect("accept");
            assert_eq!(points, plan.weight_points);
            store.upsert_symphony_issue(&plan, 17).expect("idempotent");
            assert_eq!(
                store.get_symphony_issue("work").expect("accepted"),
                accepted
            );
            assert!(store
                .claim_symphony_issue("work", "judge", caps, 2, 18)
                .is_err());
            let (_, points) = store
                .invalidate_symphony_issue_as("admin", "work", accepted.version, 19)
                .expect("withdraw");
            assert_eq!(points, 0);
        }
    }
    let events: Vec<_> = store
        .list_audit_events(0, 200)
        .expect("events")
        .into_iter()
        .filter(|e| e.category == "symphony" && e.subject == "work")
        .collect();
    assert_eq!(events.len(), 10);
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.detail["version"], i + 1);
    }
    assert_eq!(events[8].actor, "judge");
    assert_eq!(events[9].actor, "admin");
}

#[test]
fn independent_review_matches_the_actor_set_oracle() {
    use teamloom_formal::symphony::independent_reviewer;
    for first in [None, Some(1), Some(2)] {
        for second in [None, Some(2), Some(3)] {
            let builders: Vec<u32> = first.into_iter().chain(second).collect();
            for owner in [None, Some(1), Some(3)] {
                let authors: std::collections::BTreeSet<_> =
                    builders.iter().copied().chain(owner).collect();
                for candidate in 1..=4 {
                    assert_eq!(
                        independent_reviewer(candidate, &builders, owner).is_ok(),
                        !authors.is_empty() && !authors.contains(&candidate)
                    );
                }
            }
        }
    }
}
