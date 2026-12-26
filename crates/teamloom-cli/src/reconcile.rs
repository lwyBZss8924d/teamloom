//! One GitHub snapshot per invocation. No fetch, merge, webhook or automatic publication.

use std::process::{Command, Stdio};

use serde_json::{json, Value};
use teamloom_core::guard::validate_git_oid;
use teamloom_core::TeamLoomError;

use super::TransportBackend;

const CONTEXT: &str = "teamloom/review";
const QUERY: &str = r"query($owner:String!, $name:String!, $number:Int!) {
  repository(owner:$owner, name:$name) {
    nameWithOwner
    pullRequest(number:$number) {
      number state headRefOid baseRefOid mergeCommit { oid } mergeQueueEntry { id }
      commits(last:1) { nodes { commit {
        oid statusCheckRollup { contexts(first:100) {
          pageInfo { hasNextPage }
          nodes {
            __typename
            ... on CheckRun { status conclusion }
            ... on StatusContext { context state }
          }
        } }
      } } }
    }
  }
}";

fn github(args: &[&str]) -> Result<Value, TeamLoomError> {
    let mut command = Command::new("gh");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TEAMLOOM_") {
            command.env_remove(name);
        }
    }
    let out = command
        .env("GH_PROMPT_DISABLED", "1")
        .arg("api")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    let error = || TeamLoomError::Io("GitHub API request or response failed".into());
    if !out.status.success() {
        return Err(error());
    }
    let value: Value = serde_json::from_slice(&out.stdout).map_err(|_| error())?;
    if !value["errors"].is_null() {
        return Err(error());
    }
    Ok(value)
}

fn oid(value: &Value) -> Result<&str, TeamLoomError> {
    let Some(id) = value.as_str() else {
        return Err(TeamLoomError::InvalidInput(
            "missing repository commit".into(),
        ));
    };
    validate_git_oid("repository commit", id)?;
    Ok(id)
}

// Omit our own status to avoid a new PR waiting forever on its own pending status.
fn ci_state(contexts: &Value) -> &'static str {
    let Some(nodes) = contexts["nodes"].as_array() else {
        return "pending";
    };
    let mut complete = contexts["pageInfo"]["hasNextPage"] == false;
    let mut green = false;
    for node in nodes {
        let result = match node["__typename"].as_str() {
            Some("StatusContext") if node["context"] == CONTEXT => continue,
            Some("StatusContext") => node["state"].as_str(),
            Some("CheckRun") if node["status"] == "COMPLETED" => node["conclusion"].as_str(),
            _ => None,
        };
        match result {
            Some("SUCCESS") => green = true,
            Some(
                "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED"
                | "STARTUP_FAILURE",
            ) => return "failure",
            _ => complete = false,
        }
    }
    if complete && green {
        "success"
    } else {
        "pending"
    }
}

pub(super) async fn run(
    backend: &TransportBackend,
    token: Option<&str>,
    repo: &str,
    pr: u32,
    publish: bool,
    permit_id: Option<&str>,
) -> Result<Value, TeamLoomError> {
    let valid = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    };
    let (owner, name) = repo
        .split_once('/')
        .filter(|(o, n)| valid(o) && valid(n) && pr > 0)
        .ok_or_else(|| {
            TeamLoomError::InvalidInput(
                "expected --repo OWNER/NAME and a positive PR number".into(),
            )
        })?;
    let snapshot = github(&[
        "graphql",
        "-f",
        &format!("query={QUERY}"),
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("name={name}"),
        "-F",
        &format!("number={pr}"),
    ])?;
    let repository = &snapshot["data"]["repository"];
    let pull = &repository["pullRequest"];
    if pull["number"] != pr
        || !repository["nameWithOwner"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(repo))
    {
        return Err(TeamLoomError::Conflict(
            "repository or pull request mismatch".into(),
        ));
    }
    let head = oid(&pull["headRefOid"])?;
    let mut report = json!({"repo":repo,"pr_number":pr,"head_sha":head,"published":false});
    match pull["state"].as_str() {
        Some("MERGED") => {
            let landed = oid(&pull["mergeCommit"]["oid"])?;
            report["merge"] = backend
                .call(
                    "POST",
                    "/api/scrum/observe-merge",
                    token,
                    Some(&json!({"pr_number":pr,"merged_head_sha":head,"merge_commit_sha":landed})),
                )
                .await?;
            report["state"] = json!("merged");
            return Ok(report);
        }
        Some("CLOSED") => {
            // Closing an unmerged PR cannot settle a tracked merge attempt.
            report["state"] = json!("closed");
            return Ok(report);
        }
        Some("OPEN") => {}
        _ => {
            return Err(TeamLoomError::InvalidInput(
                "unknown repository PR state".into(),
            ))
        }
    }
    let queued = pull["mergeQueueEntry"]["id"].is_string();
    report["state"] = json!(if queued { "queued" } else { "open" });
    let base = oid(&pull["baseRefOid"])?;
    let commit = &pull["commits"]["nodes"][0]["commit"];
    if oid(&commit["oid"])? != head {
        return Err(TeamLoomError::Conflict(
            "check results refer to another head".into(),
        ));
    }
    report["target_tip_sha"] = json!(base);
    let ci = ci_state(&commit["statusCheckRollup"]["contexts"]);
    let synced = backend
        .call(
            "POST",
            "/api/scrum/sync-head",
            token,
            Some(&json!({"pr_number":pr,"new_head_sha":head,"new_base_sha":base,"target_tip_sha":base})),
        )
        .await?;
    let record = backend
        .call(
            "POST",
            "/api/scrum/ci",
            token,
            Some(&json!({"pr_number":pr,"target_head_sha":head,"ci_state":ci})),
        )
        .await?;
    if record["pr_number"] != pr
        || record["head_sha"] != head
        || record["base_sha"] != synced["base_sha"]
        || record["patch_hash"] != synced["patch_hash"]
        || record["ci_state"] != ci
    {
        return Err(TeamLoomError::Conflict(
            "record changed during reconciliation".into(),
        ));
    }
    let Some(check @ ("pending" | "failure" | "success")) = record["repository_check"].as_str()
    else {
        return Err(TeamLoomError::Conflict(
            "server did not return a review status".into(),
        ));
    };
    if publish {
        let response = github(&[
            "--method",
            "POST",
            &format!("repos/{repo}/statuses/{head}"),
            "-f",
            &format!("context={CONTEXT}"),
            "-f",
            &format!("state={check}"),
        ])?;
        if response["context"] != CONTEXT || response["state"] != check {
            return Err(TeamLoomError::Conflict(
                "unconfirmed status publication".into(),
            ));
        }
        report["published"] = json!(true);
    }
    if let (true, Some(id)) = (queued, permit_id) {
        report["queue"] = backend
            .call(
                "POST",
                "/api/scrum/merge-result",
                token,
                Some(&json!({"pr_number":pr,"head_sha":head,"result":"queued","permit_id":id})),
            )
            .await?;
    }
    report["circuit"] = record;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_rollup_requires_independent_complete_evidence() {
        let own = json!({"__typename":"StatusContext","context":CONTEXT,"state":"FAILURE"});
        let ok = json!({"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"});
        let failure = json!({"__typename":"StatusContext","context":"ci","state":"ERROR"});
        let summary = |more, nodes| json!({"pageInfo":{"hasNextPage":more},"nodes":nodes});
        assert_eq!(ci_state(&summary(false, vec![&own])), "pending");
        assert_eq!(ci_state(&summary(false, vec![&own, &ok])), "success");
        assert_eq!(ci_state(&summary(true, vec![&own, &ok])), "pending");
        assert_eq!(
            ci_state(&summary(false, vec![&ok, &Value::Null])),
            "pending"
        );
        assert_eq!(ci_state(&summary(false, vec![&failure, &ok])), "failure");
    }
}
