//! Derive patch identity from an operator-configured, already populated bare repository.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use teamloom_formal::circuit::{check_patch_evidence, CircuitError};

use crate::guard::{compute_verbatim_patch_id, nonzero_digest_u64, validate_git_oid};
use crate::TeamLoomError;

fn git(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .arg("--no-replace-objects")
        .arg("--git-dir")
        .arg(repo)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub(crate) fn bare_dir(path: &Path) -> Result<PathBuf, TeamLoomError> {
    let repo = path.canonicalize()?;
    let result = git(&repo)
        .args(["rev-parse", "--is-bare-repository"])
        .output()?;
    if !result.status.success() || result.stdout != b"true\n" {
        return Err(TeamLoomError::InvalidInput(
            "expected a bare Git repository".into(),
        ));
    }
    Ok(repo)
}

/// Resolve the unique target commit actually contained in a proposed head.
pub(crate) fn merge_base(repo: &Path, tip: &str, head: &str) -> Result<String, TeamLoomError> {
    let result = git(repo)
        .args(["merge-base", "--all", tip, head])
        .output()?;
    let base = String::from_utf8_lossy(&result.stdout);
    if !result.status.success() || base.lines().count() != 1 {
        validate_commits(repo, tip, head)?;
        return Err(TeamLoomError::Conflict(
            "missing or ambiguous merge base".into(),
        ));
    }
    let base = base.trim();
    validate_git_oid("merge_base", base)?;
    Ok(base.to_owned())
}

fn validate_commits(repo: &Path, base: &str, head: &str) -> Result<(), TeamLoomError> {
    for oid in [base, head] {
        validate_git_oid("commit", oid)?;
        let ty = git(repo).args(["cat-file", "-t", oid]).output()?;
        if !ty.status.success() || ty.stdout != b"commit\n" {
            return Err(TeamLoomError::InvalidInput(format!(
                "commit {oid} unavailable in configured Git repository"
            )));
        }
    }
    Ok(())
}

fn repository_patch(repo: &Path, base: &str, head: &str) -> Result<(String, u64), TeamLoomError> {
    validate_commits(repo, base, head)?;
    // Stream arbitrarily large binary patches and check both processes, including partial diffs.
    let mut diff = git(repo)
        .args([
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
            head,
            "--",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let input = diff
        .stdout
        .take()
        .ok_or_else(|| TeamLoomError::Io("missing git diff pipe".into()))?;
    let patch = git(repo)
        .args(["patch-id", "--verbatim"])
        .stdin(input)
        .output();
    let status = diff.wait()?;
    let patch = patch?;
    let text = String::from_utf8_lossy(&patch.stdout);
    let mut lines = text.lines();
    let id = lines
        .next()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_default();
    if !status.success() || !patch.status.success() || id.is_empty() || lines.next().is_some() {
        return Err(TeamLoomError::InvalidInput(
            "could not derive one nonempty verbatim patch from Git".into(),
        ));
    }
    validate_git_oid("patch_id", id)?;
    Ok((id.to_owned(), nonzero_digest_u64(id.as_bytes())))
}

pub(crate) fn patch_identity(
    repo: Option<&Path>,
    base: &str,
    head: &str,
    diff: &[u8],
) -> Result<(String, u64), TeamLoomError> {
    let native = repo
        .map(|dir| repository_patch(dir, base, head))
        .transpose()?;
    let supplied = (!diff.is_empty())
        .then(|| compute_verbatim_patch_id(diff))
        .transpose()?;
    check_patch_evidence(native.is_some(), supplied.is_some(), native == supplied).map_err(
        |err| match err {
            CircuitError::InvalidZeroIdentity => TeamLoomError::InvalidInput(
                "supply --diff-file or configure a server-side bare repository".into(),
            ),
            other => TeamLoomError::CircuitViolation(other),
        },
    )?;
    native
        .or(supplied)
        .ok_or_else(|| TeamLoomError::InvalidInput("missing patch evidence".into()))
}
