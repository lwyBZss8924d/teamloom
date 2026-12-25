//! Input validation, secret redaction/rejection, SHA-256 digests, and `git patch-id --verbatim`.
//!
//! Calls `teamloom_formal::a2a_guard` directly so every identifier, Git OID, relative path,
//! control-character check, and English-only autonomous A2A check is backed by Verus proofs.

use std::io::Write;
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};
use teamloom_formal::a2a_guard::{
    has_cjk_codepoints, has_control_or_bidi_codepoints, is_safe_shared_rel_path,
    is_valid_git_oid_bytes, is_valid_identifier_bytes, verify_attachment_digest,
};

use crate::error::TeamLoomError;

/// Validate a bounded shell-safe identifier (`^[A-Za-z0-9][A-Za-z0-9._:-]{0,99}$`, no `..`).
pub fn validate_identifier(field: &str, value: &str) -> Result<(), TeamLoomError> {
    if !is_valid_identifier_bytes(value.as_bytes()) {
        return Err(TeamLoomError::InvalidInput(format!(
            "{field} '{value}' must match ^[A-Za-z0-9][A-Za-z0-9._:-]{{0,99}}$ without '..'"
        )));
    }
    Ok(())
}

/// Validate a 40-character lowercase hexadecimal Git commit or tree SHA-1 OID (`N8`).
pub fn validate_git_oid(field: &str, value: &str) -> Result<(), TeamLoomError> {
    if !is_valid_git_oid_bytes(value.as_bytes()) {
        return Err(TeamLoomError::InvalidInput(format!(
            "{field} '{value}' must be an exact 40-character lowercase hex Git SHA"
        )));
    }
    Ok(())
}

/// Validate a confined relative path inside the shared cross-host artifact workspace.
pub fn validate_shared_rel_path(rel_path: &str) -> Result<(), TeamLoomError> {
    if !is_safe_shared_rel_path(rel_path.as_bytes()) {
        return Err(TeamLoomError::InvalidInput(format!(
            "unsafe shared relative path '{rel_path}'"
        )));
    }
    Ok(())
}

/// Validate autonomous English-only A2A text against control/bidi spoofing (`N7`), CJK characters,
/// and credential/secret leakage (`C11`, `N6`).
pub fn validate_english_a2a_text(
    field: &str,
    text: &str,
    allow_newlines: bool,
) -> Result<(), TeamLoomError> {
    if text.trim().is_empty() {
        return Err(TeamLoomError::InvalidInput(format!(
            "{field} cannot be empty"
        )));
    }
    let cps: Vec<u32> = text
        .chars()
        .map(|ch| {
            if allow_newlines && (ch == '\n' || ch == '\t') {
                0x20
            } else {
                u32::from(ch)
            }
        })
        .collect();

    if has_control_or_bidi_codepoints(&cps) {
        return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
            "{field} contains forbidden ASCII/C1 control, escape, CR/LF, or bidi characters"
        )));
    }
    if has_cjk_codepoints(&cps) {
        return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
            "{field} contains non-English CJK characters; autonomous A2A envelopes must be English-only"
        )));
    }
    if let Some(kind) = detect_secret_pattern(text) {
        return Err(TeamLoomError::SecretOrInjectionBlocked(format!(
            "{field} contains forbidden credential/secret pattern ({kind})"
        )));
    }
    Ok(())
}

/// Detect common API keys, 1Password secret URIs, private PEM blocks, AWS keys, and bearer JWTs.
pub fn detect_secret_pattern(text: &str) -> Option<&'static str> {
    let prefixes: &[(&str, &str)] = &[
        ("op://", "1password_reference"),
        ("github_pat_", "github_fine_grained_pat"),
        ("ghp_", "github_classic_pat"),
        ("gho_", "github_oauth_token"),
        ("ghu_", "github_user_token"),
        ("ghs_", "github_server_token"),
        ("ghr_", "github_refresh_token"),
        ("sk-proj-", "openai_project_key"),
        ("sk-ant-", "anthropic_api_key"),
        ("sk-or-v1-", "openrouter_api_key"),
        ("-----BEGIN ", "pem_key_header"),
        ("xoxb-", "slack_bot_token"),
    ];
    let is_word_start =
        |idx: usize| -> bool { idx == 0 || !text.as_bytes()[idx - 1].is_ascii_alphanumeric() };
    for (needle, label) in prefixes {
        if *needle == "-----BEGIN " {
            if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
                return Some(label);
            }
        } else {
            for (idx, _) in text.match_indices(needle) {
                if is_word_start(idx) {
                    return Some(label);
                }
            }
        }
    }

    // Generic `sk-<20+ alnum/dash/underscore>` token detector (word-start only so `task-list...` is never rejected — `O6`).
    for (idx, _) in text.match_indices("sk-") {
        if !is_word_start(idx) {
            continue;
        }
        let tail = &text[idx + 3..];
        let run = tail
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
            .count();
        if run >= 20 {
            return Some("generic_sk_secret");
        }
    }

    // AWS access key ID (`AKIA` + 16 uppercase alphanumeric bytes, word-start only).
    for (idx, _) in text.match_indices("AKIA") {
        if !is_word_start(idx) {
            continue;
        }
        let tail = &text[idx + 4..];
        let run = tail
            .bytes()
            .take(16)
            .filter(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            .count();
        if run == 16 {
            return Some("aws_access_key_id");
        }
    }

    // 3-segment base64url JWT (`eyJ...`).
    for token in text.split_whitespace() {
        let clean = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
        if clean.starts_with("eyJ") {
            let parts: Vec<&str> = clean.split('.').collect();
            if parts.len() == 3
                && parts[1].starts_with("eyJ")
                && parts.iter().all(|p| {
                    p.len() >= 8
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                })
            {
                return Some("jwt_token");
            }
        }
    }
    None
}

/// Compute lowercase hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Project arbitrary bytes deterministically onto a non-zero `u64` digest for `teamloom-formal`.
pub fn nonzero_digest_u64(bytes: &[u8]) -> u64 {
    let digest = Sha256::digest(bytes);
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&digest[..8]);
    let raw = u64::from_be_bytes(buf);
    if raw == 0 {
        1
    } else {
        raw
    }
}

/// Verify attachment SHA-256 equality via Verus-verified `verify_attachment_digest` (`C15`).
pub fn verify_sha256_match(expected_hex: &str, observed_bytes: &[u8]) -> bool {
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let observed_hex = sha256_hex(observed_bytes);
    if !expected_hex.eq_ignore_ascii_case(&observed_hex) {
        return false;
    }
    let exp_id = nonzero_digest_u64(expected_hex.to_ascii_lowercase().as_bytes());
    let obs_id = nonzero_digest_u64(observed_hex.as_bytes());
    verify_attachment_digest(exp_id, obs_id)
}

/// Compute a canonical verbatim patch identity (`git patch-id --verbatim`) for `diff_bytes` (`C4`, `I3`).
///
/// Unlike `git patch-id --stable`, `--verbatim` preserves indentation and whitespace semantics so
/// moving a statement into or out of a Python `if` guard always produces a distinct patch identity!
pub fn compute_verbatim_patch_id(diff_bytes: &[u8]) -> Result<(String, u64), TeamLoomError> {
    if let Ok(mut child) = Command::new("git")
        .args(["patch-id", "--verbatim"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(diff_bytes);
        }
        if let Ok(output) = child.wait_with_output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut commit_patch_ids = Vec::new();
                for line in text.lines() {
                    if let Some(first_tok) = line.split_whitespace().next() {
                        if is_valid_git_oid_bytes(first_tok.as_bytes()) {
                            commit_patch_ids.push(first_tok.to_string());
                        }
                    }
                }
                if commit_patch_ids.len() == 1 {
                    let single = &commit_patch_ids[0];
                    let id = nonzero_digest_u64(single.as_bytes());
                    return Ok((single.clone(), id));
                } else if commit_patch_ids.len() > 1 {
                    let joined = commit_patch_ids.join("\n");
                    let series_hex = sha256_hex(joined.as_bytes())[..40].to_string();
                    let id = nonzero_digest_u64(series_hex.as_bytes());
                    return Ok((series_hex, id));
                }
            }
        }
    }
    let fallback_hex = sha256_hex(diff_bytes);
    let patch_hex = fallback_hex[..40].to_string();
    let id = nonzero_digest_u64(patch_hex.as_bytes());
    Ok((patch_hex, id))
}
