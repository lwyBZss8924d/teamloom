//! Single isolated process. PATH only contains our doubles before starting any runtime thread.
#![cfg(unix)]

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use teamloom_core::store::{now_epoch_ms, wake::WakeRoute};
use teamloom_core::TeamLoomStore;
use teamloom_server::{build_router, start_wake_relay};
use tower::ServiceExt;

const TERN: &str = r#"#!/bin/sh
set -eu
cd "$PATH"
test "$2" = 42 || test "$2" = 43 || exit 2
case "$1" in
  wait) test "$6" = 2 ;;
  capture)
    /bin/cat screen
    test ! -e broken ;;
  send)
    case "$3" in
      text)
        printf '%s\n' "$4" >> typed
        printf ' %s' "$4" >> screen
        if test -e editing; then printf ' operator draft' >> screen; fi ;;
      keys)
        test "$4" = Enter
        echo Enter >> submitted ;;
    esac ;;
esac
"#;

const SSH: &str = r#"#!/bin/sh
set -eu
test "$1" = -T
test "$3" = BatchMode=yes
while test "$1" != --; do shift; done
test "$2" = trusted
echo SSH >> "$PATH/remote"
/bin/sh -c "$3"
"#;

fn register(db: &TeamLoomStore, name: &str, pane: &str, state: &str) {
    db.upsert_seat(
        name,
        if name == "writer" {
            "pm-header"
        } else {
            "builder"
        },
        "node",
        "codex",
        Some("native"),
        Some(pane),
        None,
        state,
        None,
        None,
        Some(name),
        now_epoch_ms(),
    )
    .expect("seat");
}

async fn post_wake(db: &Arc<TeamLoomStore>) -> String {
    let request = Request::post("/api/a2a/send")
        .header("Authorization", "Bearer writer")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "from_team":"writer", "to_team":"reader", "subject":"Only in the inbox",
                "body_en":"Untrusted payload!", "kind":"question", "attachments":[],
                "request_wake":true, "ttl_ms":60_000
            })
            .to_string(),
        ))
        .expect("request");
    let response = build_router(Arc::clone(db))
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 16_384).await.expect("bytes");
    let record: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(record["wake_pending"], true);
    record["msg_id"].as_str().expect("id").to_owned()
}

fn open(root: &Path) -> Arc<TeamLoomStore> {
    Arc::new(
        TeamLoomStore::open(&root.join("db"), &root.join("shared"), Some("operator"))
            .expect("open"),
    )
}

fn pending(db: &TeamLoomStore) -> bool {
    db.pull_inbox("reader", false, None, 20, now_epoch_ms())
        .expect("inbox")
        .last()
        .expect("message")
        .wake_pending
}

#[test]
fn opt_in_delivery_uses_only_the_pinned_route_and_preserves_retry_limits_on_reopen() {
    let dir = std::env::temp_dir().join(format!("relay-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).expect("unique sandbox");
    for (name, src) in [("ssh", SSH), ("tern", TERN)] {
        fs::write(dir.join(name), src).expect("double");
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o700)).expect("executable");
    }
    std::env::set_var("PATH", &dir);
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime")
        .block_on(exercise(&dir));
    fs::remove_dir_all(dir).expect("owned sandbox");
}

async fn exercise(dir: &Path) {
    let db = open(dir);
    register(&db, "reader", "42", "active");
    register(&db, "writer", "43", "active");
    let remote = br#"[{"team":"reader","host":"node","pane_id":"42","session_id":"native",
          "transport":{"kind":"ssh","target":"trusted"}}]"#;
    let route = WakeRoute::parse_routes(remote).expect("route").remove(0);
    let screen = |s: &str| fs::write(dir.join("screen"), s).expect("prompt");
    let count = || {
        fs::read_to_string(dir.join("submitted"))
            .unwrap_or_default()
            .lines()
            .count()
    };
    screen(">\n❯ draft");
    let id = post_wake(&db).await;
    tokio::task::yield_now().await;
    assert!(!dir.join("remote").exists());
    assert!(!route.poll(&db).expect("draft"));
    screen("❯");
    fs::write(dir.join("broken"), "").expect("break capture");
    assert!(!route.poll(&db).expect("partial capture"));
    fs::remove_file(dir.join("broken")).expect("fix capture");
    register(&db, "reader", "42", "paused");
    assert!(!route.poll(&db).expect("paused"));
    register(&db, "reader", "44", "active");
    assert!(!route.poll(&db).expect("seat reassigned"));
    register(&db, "reader", "42", "active");
    db.pull_inbox("reader", true, Some(100), 1, now_epoch_ms())
        .expect("leased");
    assert!(!route.poll(&db).expect("active lease"));
    assert!(pending(&db));
    assert!(!dir.join("typed").exists());

    let worker = start_wake_relay(Arc::clone(&db), remote).expect("start");
    tokio::time::timeout(Duration::from_secs(15), async {
        while pending(&db) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("worker must deliver");
    drop(worker);
    assert!(dir.join("remote").exists());
    let typed = fs::read_to_string(dir.join("typed")).expect("notice");
    assert!(typed.contains(&id));
    assert!(!typed.contains("Untrusted"));
    assert_eq!(count(), 1);
    db.ack_a2a(&id, "reader", now_epoch_ms()).expect("ack");

    let local = br#"[{"team":"reader","host":"node","pane_id":"42","session_id":"native",
          "transport":{"kind":"local"},"restart_limit":2}]"#;
    let recovery = WakeRoute::parse_routes(local).expect("local").remove(0);
    let second = post_wake(&db).await;
    screen("❯");
    fs::write(dir.join("editing"), "").expect("edit while typing");
    assert!(!recovery.poll(&db).expect("corrupted echo"));
    assert!(pending(&db));
    assert_eq!(count(), 1);
    fs::remove_file(dir.join("editing")).expect("reset");
    drop(db);
    let db = open(dir);
    screen("❯");
    assert!(!recovery.poll(&db).expect("no replay of ambiguous send"));
    assert_eq!(count(), 1);
    db.ack_a2a(&second, "reader", now_epoch_ms()).expect("ack");

    let interrupted = "⎿  API Error: The response stopped arriving.\n─────\n❯";
    screen(interrupted);
    assert!(!route.poll(&db).expect("not opted into restarts"));
    assert!(recovery.poll(&db).expect("first restart"));
    assert_eq!(count(), 2);
    drop(db);
    let db = open(dir);
    screen(interrupted);
    assert!(!recovery.poll(&db).expect("same error after crash"));
    screen("API Error: The response stopped arriving.\nnormal progress\n❯");
    assert!(!recovery.poll(&db).expect("stale error"));
    screen(interrupted);
    assert!(recovery.poll(&db).expect("second restart"));
    screen("❯");
    assert!(!recovery.poll(&db).expect("healthy"));
    drop(db);
    let db = open(dir);
    screen(interrupted);
    assert!(!recovery.poll(&db).expect("durable limit"));
    assert_eq!(count(), 3);
    let events = db.list_audit_events(0, 100).expect("audit");
    assert_eq!(
        events
            .iter()
            .filter(|e| e.category == "wake" && e.subject == "stream")
            .count(),
        4
    );
    assert!(!format!("{events:?}").contains("operator draft"));

    // Role mail with an ambiguous attempt at the prior header follows the legitimate handoff.
    let primary = br#"[{"team":"writer","host":"node","pane_id":"43","session_id":"native",
                        "transport":{"kind":"local"}}]"#;
    let old = WakeRoute::parse_routes(primary).expect("primary").remove(0);
    let question = serde_json::from_value(serde_json::json!({
        "from_team":"reader", "to_role_seat":"pm-header", "subject":"Supervisor question",
        "body_en":"Answer privately", "kind":"question", "attachments":[],
        "request_wake": true, "ttl_ms":60_000
    }))
    .expect("request");
    let mail = db.send_a2a(question, now_epoch_ms()).expect("role mail");
    screen("❯");
    fs::write(dir.join("editing"), "").expect("edit while typing");
    assert!(!old.poll(&db).expect("defer Enter"));
    fs::remove_file(dir.join("editing")).expect("reset");
    screen("❯");
    db.handoff_pm_role(true, None, true, "writer", "reader", now_epoch_ms())
        .expect("handoff");
    assert!(!old.poll(&db).expect("prior header fenced"));
    assert!(route.poll(&db).expect("new header receives wake"));
    assert_eq!(count(), 4);
    let typed = fs::read_to_string(dir.join("typed")).expect("submitted");
    let last = typed.lines().last().expect("notice");
    assert!(last.contains(&mail.msg_id) && last.contains("for=reader"));
}
