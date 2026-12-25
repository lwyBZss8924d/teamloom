//! Automated Zero-Secret, Private-Subnet, and External-Denylist Hygiene Gate for OSS Publication.
//!
//! Scans every tracked/source file in the `teamloom` workspace without embedding any private
//! identifiers inside the repository itself. Operators can optionally point
//! `TEAMLOOM_HYGIENE_DENYLIST_FILE` at an external newline-delimited denylist file during local
//! pre-push verification.

use std::fs;
use std::path::{Path, PathBuf};

use teamloom_core::guard::detect_secret_pattern;

fn collect_repo_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("read_dir");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if matches!(name, ".git" | "target" | ".teamloom" | ".DS_Store") {
            continue;
        }
        if path.is_dir() {
            collect_repo_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn contains_rfc1918_lan_ip(text: &str) -> Option<String> {
    for tok in text.split(|c: char| !c.is_ascii_digit() && c != '.') {
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() != 4 || parts.iter().any(|p| p.is_empty() || p.len() > 3) {
            continue;
        }
        let octets: Result<Vec<u8>, _> = parts.iter().map(|p| p.parse::<u8>()).collect();
        let Ok(o) = octets else {
            continue;
        };
        let is_private = o[0] == 10
            || (o[0] == 192 && o[1] == 168)
            || (o[0] == 172 && (16..=31).contains(&o[1]));
        if is_private {
            return Some(tok.to_string());
        }
    }
    None
}

#[test]
fn repository_contains_zero_secrets_private_subnets_or_workstation_paths() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");

    let mut external_needles: Vec<String> = Vec::new();
    if let Ok(denylist_path) = std::env::var("TEAMLOOM_HYGIENE_DENYLIST_FILE") {
        if !denylist_path.trim().is_empty() {
            let raw = fs::read_to_string(&denylist_path)
                .expect("read external TEAMLOOM_HYGIENE_DENYLIST_FILE");
            for line in raw.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    external_needles.push(trimmed.to_ascii_lowercase());
                }
            }
        }
    }

    let workstation_prefixes = ["/users/", "/volumes/"];

    let mut files = Vec::new();
    collect_repo_files(repo_root, &mut files);
    assert!(!files.is_empty(), "expected repository files to scan");

    for path in files {
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&raw);
        let is_guard_or_test = path.to_string_lossy().contains("guard.rs")
            || path.to_string_lossy().contains("tests/");
        if !is_guard_or_test {
            if let Some(secret_kind) = detect_secret_pattern(&text) {
                panic!(
                    "hygiene failure: file '{}' matched credential pattern '{}'",
                    path.display(),
                    secret_kind
                );
            }
        }
        if let Some(ip) = contains_rfc1918_lan_ip(&text) {
            panic!(
                "hygiene failure: file '{}' contains RFC-1918 private LAN IP '{}'",
                path.display(),
                ip
            );
        }
        let lower = text.to_ascii_lowercase();
        if !path.ends_with("hygiene_zero_leak.rs") {
            for prefix in workstation_prefixes {
                assert!(
                    !lower.contains(prefix),
                    "hygiene failure: file '{}' contains workstation path prefix '{}'",
                    path.display(),
                    prefix
                );
            }
        }
        for needle in &external_needles {
            assert!(
                !lower.contains(needle),
                "hygiene failure: file '{}' matched external denylist entry",
                path.display()
            );
        }
    }
}
