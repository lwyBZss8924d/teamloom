//! Automated Zero-Private-Leak & Former-Name Hygiene Gate for Open-Source Publication.
//!
//! Scans every non-build file in the `teamloom` repository root and asserts zero leakage of
//! private project names, hostnames, LAN subnets, personal emails, secret URIs, or old working names.
//! Forbidden needles are assembled dynamically so this test file itself stays 100% generic.

use std::fs;
use std::path::{Path, PathBuf};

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

#[test]
fn repository_contains_zero_private_homelab_or_former_name_leaks() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");

    let forbidden: Vec<String> = vec![
        ["data", "doctor"].concat(),
        ["cel", "hive"].concat(),
        ["fk", "dev"].concat(),
        ["fastkb", "-dev"].concat(),
        ["sm961", "_1t"].concat(),
        ["10.1.", "1."].concat(),
        ["atrhur", "-homelab"].concat(),
        ["arthur", "-homelab"].concat(),
        ["sj11", "2358"].concat(),
        ["leila", "vicki"].concat(),
        ["claude", "2000"].concat(),
        ["pm-self", "-harness"].concat(),
        ["pm_self", "_harness"].concat(),
        ["ui2hktsv", "dem6rq66"].concat(),
    ];

    let mut files = Vec::new();
    collect_repo_files(repo_root, &mut files);
    assert!(!files.is_empty(), "expected repository files to scan");

    for path in files {
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let lower = String::from_utf8_lossy(&raw).to_ascii_lowercase();
        for needle in &forbidden {
            assert!(
                !lower.contains(needle),
                "hygiene failure: file '{}' matched forbidden private/legacy token '{}'",
                path.display(),
                needle
            );
        }
    }
}
