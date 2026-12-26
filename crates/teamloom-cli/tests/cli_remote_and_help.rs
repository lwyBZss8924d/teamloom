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
    cmd.env_remove("TEAMLOOM_EXPECTED_EPOCH");
    cmd.env_remove("TEAMLOOM_GIT_DIR");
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

    let (ok, response, _) = run_cli(
        &url,
        Some("tok-op"),
        &[
            "swarm",
            "upsert",
            "--team",
            "future",
            "--role",
            "builder",
            "--host",
            "node-a",
            "--client",
            "agent",
            "--expected-epoch",
            "2",
        ],
    );
    assert!(!ok);
    assert_eq!(response["http_status"], 409);
    assert!(response["error"]
        .as_str()
        .expect("error")
        .contains("StaleLeaderEpoch"));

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

    let (ok, project, err) = run_cli(
        &url,
        Some("tok-op"),
        &[
            "kanban",
            "project",
            "--project",
            "archive",
            "--scope",
            "SP-1",
            "--freeze",
        ],
    );
    assert!(ok, "{err}");
    assert_eq!(project["frozen"], true);
    let (ok, view, err) = run_cli(
        &url,
        Some("tok-hdr"),
        &["kanban", "list", "--project", "archive"],
    );
    assert!(ok, "{err}");
    assert_eq!(view["sprints"][0]["scope"], "SP-1");
    let (ok, _, err) = run_cli(
        &url,
        Some("tok-op"),
        &[
            "kanban",
            "upsert-card",
            "--scope",
            "SP-1",
            "--card-id",
            "C-1",
            "--state",
            "done",
            "--actor",
            "hdr",
        ],
    );
    assert!(!ok && err.contains("ProjectFrozen"), "{err}");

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
    let (ok, synced, raw) = run_cli(
        &url,
        Some("tok-op"),
        &[
            "scrum",
            "sync-head",
            "--pr",
            "9",
            "--head-sha",
            head,
            "--base-sha",
            base,
            "--diff-file",
            diff_file.to_str().expect("path"),
        ],
    );
    assert!(ok, "{raw}");
    assert_eq!(synced["patch_hash"], ph);

    assert!(
        run_cli(
            &url,
            Some("tok-op"),
            &[
                "scrum",
                "ci",
                "--expected-epoch",
                "1",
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
                "--verifier",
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

#[test]
fn review_gate_selectors_conflict() {
    let out = Command::new(bin_path())
        .args([
            "scrum",
            "review",
            "--delivery",
            "--verifier",
            "--reviewer",
            "v",
            "--pr",
            "1",
            "--patch-hash",
            "a",
            "--verdict",
            "pass",
        ])
        .output()
        .expect("conflicting selectors");
    assert_eq!(out.status.code(), Some(2));
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("--verifier") && message.contains("--delivery"));
}

#[test]
fn bare_repository_pins_verbatim_patch_across_rebased_heads() {
    let dir = std::env::temp_dir().join(format!("teamloom-repo-{}", Uuid::new_v4()));
    let repo = dir.join("source");
    let bare = dir.join("bare.git");
    fs::create_dir_all(&repo).expect("test repository");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("PATH"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout)
            .expect("git output")
            .trim_end()
            .to_owned()
    };
    git(&["init", "-q", "--object-format=sha1"]);
    let commit = |file: &str, content: &str| {
        fs::write(repo.join(file), content).expect("write fixture");
        git(&["add", file]);
        git(&["commit", "-qm", "fixture"]);
        git(&["rev-parse", "HEAD"])
    };
    let base = commit("logic", "start\n");
    let first = commit("logic", "    work()\n");
    let expected = git(&["diff", &base, &first]) + "\n";
    let old_patch = dir.join("old.diff");
    fs::write(&old_patch, &expected).expect("caller evidence");
    git(&["checkout", "-q", "-b", "alternate", &base]);
    let new_base = commit("unrelated", "base only\n");
    let rebased = commit("logic", "    work()\n");
    let changed = commit("logic", "work()\n");
    let tree = git(&["rev-parse", "HEAD^{tree}"]);
    git(&["clone", "--bare", "-q", ".", "../bare.git"]);
    let path = std::env::join_paths(std::iter::once(dir.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").expect("PATH"),
    )))
    .expect("fixture search path");
    let invoke = |args: &[&str]| {
        let out = Command::new(bin_path())
            .env_clear()
            .env("PATH", &path)
            .env(
                "TEAMLOOM_TOKEN",
                if args.starts_with(&["scrum", "review"]) {
                    "check-seat"
                } else {
                    "fixture"
                },
            )
            .env("TEAMLOOM_OPERATOR_TOKEN", "fixture")
            .env("TEAMLOOM_EXPECTED_EPOCH", "1")
            .current_dir(&dir)
            .arg("--git-dir")
            .arg(&bare)
            .args(args)
            .output()
            .expect("run CLI");
        let parsed: Value = serde_json::from_slice(if out.status.success() {
            &out.stdout
        } else {
            &out.stderr
        })
        .expect("JSON response");
        parsed
    };
    for (team, role) in [
        ("header", "pm-header"),
        ("builder", "builder"),
        ("check", "pr-verifier"),
    ] {
        let created = invoke(&[
            "swarm",
            "upsert",
            "--team",
            team,
            "--role",
            role,
            "--host",
            "workstation",
            "--client",
            "agent",
            "--seat-token",
            &format!("{team}-seat"),
        ]);
        assert_eq!(created["team_name"], team, "{created}");
    }
    let register = invoke(&[
        "scrum",
        "register",
        "--pr",
        "2",
        "--owner",
        "builder",
        "--head-sha",
        &first,
        "--base-sha",
        &base,
    ]);
    let patch = teamloom_core::guard::compute_verbatim_patch_id(expected.as_bytes())
        .expect("expected patch")
        .0;
    assert_eq!(register["patch_hash"], patch, "{register}");
    let observed = invoke(&[
        "scrum",
        "sync-head",
        "--pr",
        "2",
        "--head-sha",
        &first,
        "--base-sha",
        &base,
    ]);
    assert_eq!(observed["patch_hash"], patch, "{observed}");
    let pass = invoke(&[
        "scrum",
        "review",
        "--pr",
        "2",
        "--reviewer",
        "check",
        "--verifier",
        "--patch-hash",
        &patch,
        "--verdict",
        "pass",
    ]);
    assert_eq!(pass["verifier_verdict"], "pass", "{pass}");
    let sync = |head: &str, extra: &[&str]| {
        let mut cmd = vec![
            "scrum",
            "sync-head",
            "--pr",
            "2",
            "--head-sha",
            head,
            "--base-sha",
            &new_base,
        ];
        cmd.extend_from_slice(extra);
        invoke(&cmd)
    };
    let target = invoke(&["scrum", "observe-target", "--target-tip-sha", &new_base]);
    assert_eq!(target["target_tip_sha"], new_base);
    let split = sync(&first, &[]);
    assert_eq!(split["base_sha"], base, "{split}");
    assert_eq!(split["patch_hash"], patch);
    let behind = sync(&first, &["--target-tip-sha", &new_base]);
    assert_eq!(behind["base_sha"], base, "{behind}");
    assert_eq!(behind["verifier_verdict"], "pass");
    let matching = sync(&rebased, &["--diff-file", "old.diff"]);
    assert_eq!(matching["verifier_verdict"], "pass", "{matching}");
    assert_eq!(matching["patch_hash"], patch);
    let forged = sync(&changed, &["--diff-file", "old.diff"]);
    assert_eq!(forged["http_status"], 409, "{forged}");
    for bad in [&tree, &new_base, &"0".repeat(40)] {
        let rejected = sync(bad, &["--diff-file", "old.diff"]);
        assert_eq!(rejected["http_status"], 400, "{rejected}");
    }
    let stale = sync(&changed, &["--expected-epoch", "2"]);
    assert_eq!(stale["http_status"], 409, "{stale}");
    let before = invoke(&["scrum", "list"]);
    assert_eq!(before["circuits"][0]["head_sha"], rebased, "{before}");
    let updated = sync(&changed, &[]);
    assert_eq!(updated["verifier_verdict"], "pending", "{updated}");
    assert_ne!(updated["patch_hash"], patch);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shim = dir.join("gh");
        let writes = dir.join("writes");
        let pull = serde_json::json!({
            "number":2,"state":"OPEN","headRefOid":changed,"baseRefOid":new_base,
            "commits":{"nodes":[{"commit":{"oid":changed,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},"nodes":[{"__typename":"StatusContext","context":"ci","state":"SUCCESS"}]
            }}}}]}
        });
        let snapshot = serde_json::json!({"data":{"repository":{"nameWithOwner":"org/test","pullRequest":pull}}});
        fs::write(dir.join("pr.json"), snapshot.to_string()).expect("snapshot");
        fs::write(
            &shim,
            r#"#!/bin/sh
test -z "$TEAMLOOM_TOKEN$TEAMLOOM_OPERATOR_TOKEN" || exit 1
case "$1 $2 $3" in
    "api graphql -f") cat pr.json ;;
    "api --method POST") echo "$@" >> writes
        echo '{"context":"teamloom/review","state":"failure"}' ;;
    *) exit 1 ;;
esac
"#,
        )
        .expect("fake gh");
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).expect("mode");
        let args = ["scrum", "reconcile", "--pr", "2", "--repo", "org/test"];
        let observed = invoke(&args);
        assert_eq!(observed["published"], false, "{observed}");
        assert_eq!(observed["circuit"]["ci_state"], "success");
        assert_eq!(observed["circuit"]["repository_check"], "pending");
        assert!(!writes.exists());
        let held = invoke(&[
            "scrum",
            "review",
            "--pr",
            "2",
            "--reviewer",
            "check",
            "--patch-hash",
            updated["patch_hash"].as_str().expect("patch"),
            "--verdict",
            "hold",
        ]);
        assert_eq!(held["verifier_verdict"], "hold", "{held}");
        let published = invoke(&[args.as_slice(), &["--publish"]].concat());
        assert_eq!(published["published"], true, "{published}");
        assert_eq!(published["circuit"]["repository_check"], "failure");
        assert_eq!(fs::read_to_string(writes).expect("single POST"),
            format!("api --method POST repos/org/test/statuses/{changed} -f context=teamloom/review -f state=failure\n"));
    }
    fs::remove_dir_all(&dir).expect("remove test fixture");
}

#[test]
fn viewer_uses_only_the_named_origin_without_credentials() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("viewer");
    let origin = format!("http://{}", listener.local_addr().expect("local"));
    let server = std::thread::spawn(move || {
        let mut stream = listener.accept().expect("request").0;
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("read header");
            head.push(byte[0]);
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .expect("response");
        String::from_utf8(head).expect("headers")
    });
    let (ok, _, _) = run_cli(
        "http://127.0.0.1:1",
        Some("seat-canary"),
        &["board", "view", "--viewer-url", &origin],
    );
    assert!(ok);
    let headers = server.join().expect("reply").to_ascii_lowercase();
    assert!(headers.starts_with("get /api/board/state "));
    assert!(!headers.contains("authorization") && !headers.contains("seat-canary"));
}
