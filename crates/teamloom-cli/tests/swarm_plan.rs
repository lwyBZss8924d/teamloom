//! Exercise a full local Map-Reduce invocation with stand-ins, never an actual AI client.
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use serde_json::{json, Value};
use uuid::Uuid;

#[test]
fn only_explicit_execution_runs_ready_lanes_once_and_quarantines_output() {
    let root = std::env::temp_dir().join(format!("swarm-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).expect("workspace");
    let bin = root.join("codex");
    fs::write(
        &bin,
        r#"#!/bin/sh
set -eu
test -z "${TEAMLOOM_TOKEN:-}"
test -z "${TEAMLOOM_OPERATOR_TOKEN:-}"
echo "private-client-output"
echo "private-client-error" >&2
job=$(cat)
prefix="Use no workflows or subagents. Complete a single independent pass.
"
case "$job" in
  first) case "$*" in *--no-subagents*) exit 10 ;; esac ;;
  "$prefix"*) job=${job#"$prefix"}; test "$job" != first ;;
  *) exit 11 ;;
esac
case "$job" in
  stop) echo "$job" >> trace; exit 3 ;;
  hosted) test "${0##*/}" = codex-test; test "$*" = "--cloud exec --env example -" ;;
  reduce) test -e first; test -e second; test "$2" = "--no-subagents" ;;
esac
echo "$job" >> trace
touch "$job"
"#,
    )
    .expect("fixture");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).expect("executable");
    let lane = |name: &str, needs: &[&str]| json!({"team":name,"target":{"kind":"local"},"client":"codex","worktree":root,"needs":needs,"brief_en":name});
    fs::copy(&bin, root.join("codex-test")).expect("test client");
    let path = root.join("plan.json");
    let mut hosted = lane("hosted", &[]);
    hosted["client"] = json!("codex-test-cloud");
    hosted["cloud_env"] = json!("example");
    let mut first = lane("first", &[]);
    first["mode"] = json!("native");
    let mut reduce = lane("reduce", &["first", "second"]);
    reduce["mode"] = json!("independent");
    let lanes = vec![
        reduce,
        first,
        lane("stop", &[]),
        lane("second", &[]),
        lane("blocked", &["stop"]),
        hosted,
        lane("wait-for-cloud", &["hosted"]),
    ];
    fs::write(
        &path,
        serde_json::to_vec(&json!({"max_parallel":2,"lanes":lanes})).expect("serialize"),
    )
    .expect("write");
    let invoke = |execute| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teamloom"));
        cmd.env("PATH", format!("{}:/usr/bin:/bin", root.display()))
            .env("TEAMLOOM_TOKEN", "example-secret")
            .env("TEAMLOOM_OPERATOR_TOKEN", "other-example-secret")
            .args(["swarm", "plan", "--file"])
            .arg(&path);
        if execute {
            cmd.arg("--execute");
        }
        let out = cmd.output().expect("run");
        assert_eq!(out.status.success(), !execute);
        assert!(out.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("private-client"));
        serde_json::from_slice::<Value>(&out.stdout).expect("json")
    };
    let preview = invoke(false);
    assert_eq!(preview["launches"][0]["depth"], 0);
    assert_eq!(preview["launches"][0]["mode"], "native");
    assert_eq!(preview["launches"][1]["mode"], "independent");
    assert!(!root.join("trace").exists());
    let result = invoke(true);
    assert_eq!(result["outcomes"]["reduce"], "process_ok");
    assert_eq!(result["outcomes"]["stop"], "failed");
    assert_eq!(result["outcomes"]["blocked"], "blocked");
    assert_eq!(result["outcomes"]["hosted"], "submitted");
    assert_eq!(result["outcomes"]["wait-for-cloud"], "blocked");
    assert_eq!(
        fs::read_to_string(root.join("trace"))
            .expect("trace")
            .lines()
            .count(),
        5
    );
    fs::remove_dir_all(root).expect("remove fixture");
}
