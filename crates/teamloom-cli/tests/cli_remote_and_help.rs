//! Integration tests for `teamloom-cli`:
//! 1. Verifies `--help` never leaks `TEAMLOOM_TOKEN` or `TEAMLOOM_OPERATOR_TOKEN` values (`hide_env_values = true`).
//! 2. Verifies remote `--url` HTTP client mode across `swarm`, `workspace`, `a2a`, `scrum`,
//!    bilateral `ratify-law`, `kanban`, `board`, and `status` against a live `teamloom_server`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use serde_json::Value;
use teamloom_core::TeamLoomStore;
use teamloom_server::build_router;
use uuid::Uuid;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_teamloom")
}

fn run_cli(url: &str, token: Option<&str>, args: &[&str]) -> (bool, Value, String) {
    let mut cmd = Command::new(bin_path());
    cmd.env("TEAMLOOM_URL", url);
    cmd.env_remove("TEAMLOOM_OPERATOR_TOKEN");
    if let Some(t) = token {
        cmd.env("TEAMLOOM_TOKEN", t);
    } else {
        cmd.env_remove("TEAMLOOM_TOKEN");
    }
    cmd.args(args);
    let out = cmd.output().expect("spawn teamloom binary");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let parsed = serde_json::from_str(&stdout)
        .or_else(|_| serde_json::from_str(&stderr))
        .unwrap_or(Value::Null);
    (out.status.success(), parsed, format!("{stdout}\n{stderr}"))
}

#[test]
fn cli_help_never_prints_secret_env_values() {
    let out = Command::new(bin_path())
        .arg("--help")
        .env("TEAMLOOM_TOKEN", "canary-seat-token-do-not-print")
        .env("TEAMLOOM_OPERATOR_TOKEN", "canary-op-token-do-not-print")
        .output()
        .expect("run teamloom --help");
    assert!(out.status.success());
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !combined.contains("canary-seat-token"),
        "--help leaked TEAMLOOM_TOKEN: {combined}"
    );
    assert!(
        !combined.contains("canary-op-token"),
        "--help leaked TEAMLOOM_OPERATOR_TOKEN: {combined}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_remote_http_mode_roundtrip_and_privileges() {
    let dir: PathBuf = std::env::temp_dir().join(format!("teamloom-cli-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("mkdir");
    let store = Arc::new(TeamLoomStore::open_in_memory(&dir, "tok-op").expect("store"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let url = format!("http://{addr}");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(store)).await;
    });

    // 1. Register seats as operator.
    for (team, role, tok) in [
        ("hdr", "pm-header", "tok-hdr"),
        ("pair", "pm-pair", "tok-pair"),
        ("bldr", "builder", "tok-bldr"),
        ("ver", "pr-verifier", "tok-ver"),
        ("del", "delivery-reviewer", "tok-del"),
    ] {
        let (ok, _, raw) = run_cli(
            &url,
            Some("tok-op"),
            &[
                "swarm",
                "upsert",
                "--team",
                team,
                "--role",
                role,
                "--host",
                "node-a",
                "--client",
                "claude",
                "--seat-token",
                tok,
            ],
        );
        assert!(ok, "{raw}");
    }

    // 2. Non-PM builder cannot mutate Kanban (`403`), whereas `pm-header` succeeds.
    let (ok_bldr_kb, _, _) = run_cli(
        &url,
        Some("tok-bldr"),
        &[
            "kanban",
            "upsert-card",
            "--scope",
            "SP-1",
            "--card-id",
            "C-1",
            "--title",
            "Attempted builder hijack",
            "--state",
            "done",
            "--actor",
            "bldr",
        ],
    );
    assert!(!ok_bldr_kb);

    let (ok_hdr_kb, kb_res, raw) = run_cli(
        &url,
        Some("tok-hdr"),
        &[
            "kanban",
            "upsert-card",
            "--scope",
            "SP-1",
            "--card-id",
            "C-1",
            "--title",
            "Legitimate PM card",
            "--state",
            "active",
            "--points",
            "3",
            "--actor",
            "hdr",
        ],
    );
    assert!(ok_hdr_kb, "{raw}");
    assert_eq!(kb_res["summary"]["version"], 1);

    // 3. Shared workspace artifact put/get + A2A dispatch + Result reply settlement over CLI.
    let art_file = dir.join("spec.json");
    fs::write(&art_file, br#"{"contract":"v1"}"#).expect("write spec");
    let (ok_put, att_json, raw) = run_cli(
        &url,
        Some("tok-hdr"),
        &[
            "workspace",
            "put",
            "--rel-path",
            "contracts/spec.json",
            "--file",
            art_file.to_str().expect("path"),
        ],
    );
    assert!(ok_put, "{raw}");
    let sha = att_json["sha256"].as_str().expect("sha256");

    let (ok_get, got_json, raw) = run_cli(
        &url,
        Some("tok-bldr"),
        &[
            "workspace",
            "get",
            "--rel-path",
            "contracts/spec.json",
            "--expected-sha256",
            sha,
        ],
    );
    assert!(ok_get, "{raw}");
    assert!(got_json["content_utf8"]
        .as_str()
        .expect("utf8")
        .contains("v1"));

    let brief_file = dir.join("brief.md");
    fs::write(&brief_file, "Implement contract v1.").expect("write brief");
    let (ok_send, sent_msg, raw) = run_cli(
        &url,
        Some("tok-hdr"),
        &[
            "a2a",
            "send",
            "--from",
            "hdr",
            "--to",
            "bldr",
            "--kind",
            "dispatch",
            "--subject",
            "Deliver contract v1",
            "--body-file",
            brief_file.to_str().expect("path"),
        ],
    );
    assert!(ok_send, "{raw}");
    let msg_id = sent_msg["msg_id"].as_str().expect("msg_id");

    let (ok_inb, inb, _) = run_cli(
        &url,
        Some("tok-bldr"),
        &["a2a", "inbox", "--team", "bldr", "--unread"],
    );
    assert!(ok_inb);
    assert_eq!(inb["messages"].as_array().expect("msgs").len(), 1);

    let reply_file = dir.join("reply.md");
    fs::write(&reply_file, "Delivered and verified.").expect("write reply");
    let (ok_rep, _, raw) = run_cli(
        &url,
        Some("tok-bldr"),
        &[
            "a2a",
            "send",
            "--from",
            "bldr",
            "--to",
            "hdr",
            "--kind",
            "result",
            "--in-reply-to",
            msg_id,
            "--subject",
            "Contract v1 ready",
            "--body-file",
            reply_file.to_str().expect("path"),
        ],
    );
    assert!(ok_rep, "{raw}");

    let (_, inb_after, _) = run_cli(
        &url,
        Some("tok-bldr"),
        &["a2a", "inbox", "--team", "bldr", "--unread"],
    );
    assert_eq!(inb_after["messages"].as_array().expect("msgs").len(), 0);

    // 4. Two-seat bilateral law ratification via CLI (`hdr` -> pending, `pair` -> ratified).
    let law_args = [
        "scrum",
        "ratify-law",
        "--law-id",
        "LAW-01",
        "--version",
        "1",
        "--title",
        "Two Round Breaker",
        "--body-en",
        "Trips on third distinct objected round.",
        "--header-team",
        "hdr",
        "--pair-team",
        "pair",
    ];
    let (ok_l1, l1, raw) = run_cli(&url, Some("tok-hdr"), &law_args);
    assert!(ok_l1, "{raw}");
    assert_eq!(l1["status"], "pending_peer_consent");

    let (ok_l2, l2, raw) = run_cli(&url, Some("tok-pair"), &law_args);
    assert!(ok_l2, "{raw}");
    assert_eq!(l2["status"], "ratified");

    // 5. Full PR circuit lifecycle via CLI.
    let diff_file = dir.join("pr9.diff");
    fs::write(
        &diff_file,
        "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-1\n+2\n",
    )
    .expect("write diff");
    let head = "1111111111111111111111111111111111111111";
    let base = "2222222222222222222222222222222222222222";
    let merge = "3333333333333333333333333333333333333333";
    let (ok_reg, pr_json, raw) = run_cli(
        &url,
        Some("tok-hdr"),
        &[
            "scrum",
            "register",
            "--pr",
            "9",
            "--caller-team",
            "hdr",
            "--owner",
            "bldr",
            "--head-sha",
            head,
            "--base-sha",
            base,
            "--diff-file",
            diff_file.to_str().expect("path"),
        ],
    );
    assert!(ok_reg, "{raw}");
    let ph = pr_json["patch_hash"].as_str().expect("patch_hash");

    assert!(
        run_cli(
            &url,
            Some("tok-op"),
            &[
                "scrum",
                "ci",
                "--pr",
                "9",
                "--head-sha",
                head,
                "--state",
                "success"
            ]
        )
        .0
    );
    assert!(
        run_cli(
            &url,
            Some("tok-ver"),
            &[
                "scrum",
                "review",
                "--pr",
                "9",
                "--reviewer",
                "ver",
                "--patch-hash",
                ph,
                "--verdict",
                "pass"
            ]
        )
        .0
    );
    assert!(
        run_cli(
            &url,
            Some("tok-del"),
            &[
                "scrum",
                "review",
                "--pr",
                "9",
                "--delivery",
                "--reviewer",
                "del",
                "--patch-hash",
                ph,
                "--verdict",
                "pass"
            ]
        )
        .0
    );
    assert!(
        run_cli(
            &url,
            Some("tok-hdr"),
            &[
                "scrum",
                "merge-permit",
                "--pr",
                "9",
                "--requester-team",
                "hdr"
            ]
        )
        .0
    );
    assert!(
        run_cli(
            &url,
            Some("tok-op"),
            &[
                "scrum",
                "observe-merge",
                "--pr",
                "9",
                "--head-sha",
                head,
                "--merge-sha",
                merge
            ]
        )
        .0
    );

    let (ok_st, snap, _) = run_cli(&url, Some("tok-hdr"), &["status"]);
    assert!(ok_st);
    assert_eq!(snap["laws"].as_array().expect("laws").len(), 1);
    assert_eq!(snap["pr_circuits"][0]["status"], "merged");
    assert_eq!(snap["pr_circuits"][0]["merge_conformity"], "conforming");

    srv.abort();
    let _ = fs::remove_dir_all(&dir);
}
