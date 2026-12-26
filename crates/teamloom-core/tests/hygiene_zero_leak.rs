//! OSS hygiene for the working tree and, separately, an exact outgoing Git range.
//! Diagnostics identify the rule and object, never the matched text or path.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use teamloom_core::guard::{detect_secret_pattern, sha256_hex};
use uuid::Uuid;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("scanner workspace")
}

fn denylist(repo: &Path, required: bool) -> Vec<String> {
    let Some(file) = env::var_os("TEAMLOOM_HYGIENE_DENYLIST_FILE") else {
        assert!(!required, "release requires TEAMLOOM_HYGIENE_DENYLIST_FILE");
        // The test harness captures eprintln! on success. Make reduced coverage visible in CI.
        let _ = writeln!(std::io::stderr(), "WARNING: TEAMLOOM_HYGIENE_DENYLIST_FILE is unset. Private names are not checked. This is not a release scan.");
        return vec![];
    };
    let path = Path::new(&file)
        .canonicalize()
        .expect("external denylist unavailable");
    assert!(
        path.is_file() && !path.starts_with(repo) && !path.starts_with(root()),
        "denylist must be a file outside both checkouts"
    );
    let raw = fs::read_to_string(path).expect("external denylist unreadable");
    let entries: Vec<_> = raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(str::to_lowercase)
        .collect();
    assert!(!entries.is_empty(), "external denylist has no entries");
    entries
}

// Reviewed public sentinel lines only. A new or edited line in these same files still gets checked.
fn known_sample(path: &str, line: &str) -> bool {
    let digests: &[&str] = match path {
        // Literal detector prefixes in guard.rs (no credential data).
        "crates/teamloom-core/src/guard.rs" => &[
            "d8a83520079a810c0b27a7571421a618a17a4fc5f4b7b6b6b270e87534117440",
            "dc27900a69f54ac291ea262543df9fb6a34c3d91ca933d2f98ed10cf1c3cc618",
            "8bf95bbe343a9facbf84248e83a9d3f894c634ebe67ca99df25b741ac0f3608a",
            "2726027173edb67f516bdf801000ffec3ea46dc026eaa74118583e41c13caf8e",
            "9995a153fcc534c336a98aeae5211590bdcb3aa9f7010f1e234f6d33cc23fe8d",
            "5a65b5ad4c41cbbd67902e811372109819ece3e29580d785d707a68f3fbef16a",
            "8f8162135c58bce4486d1fc2965cf83ce9ed7ff2cb19ee24a638b6cc50ecb6d0",
            "b31775fe3f4ad458ac709e7976c6e5fb3ec948a5fbba9e3501a563f1453d2d71",
            "bacc974c14be10b74240d26226f805684dec89ce92aeac9425816b017ec458c3",
            "9a66cf87d4c37b1afab653d2c1366300c2339b9b98c1c250c1ae1b873e4fa42b",
            "93033db446fe753acfc6bbca0d506dc976dbb485d2ccb566b1aed74f022f2f64",
            "72c06adf2dc978e0636eed51d4c4b59fa18a75f5822e95b2d841aace8759b999",
        ],
        // Three published rejection examples.
        "crates/teamloom-core/tests/formal_conformance.rs" => &[
            "480acced452f467ed679deb21924b1b8e8ed792259d7be9bf7ef185cb9f1c949",
            "2b67f96bb65eebec7e24ae18f47e50425843267967f1ea655d7db7c71fb48fbf",
            "e2001d4a8af6decad9b88b390739a13b63f0a8f68e6ebe281ce0d9e55a8c8a74",
        ],
        // The former scanner's literal path-prefix array occurs in earlier release candidates.
        "crates/teamloom-core/tests/hygiene_zero_leak.rs" => {
            &["015c8862bdad2b13ef39a4886d821f492aa726dfc33a04bfe2508bd8d4aa934f"]
        }
        _ => return false,
    };
    digests.contains(&sha256_hex(line.trim().as_bytes()).as_str())
}

fn private_address(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .any(|word| {
            word.trim_matches('.')
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| {
                    ip.is_private()
                        || ip.is_link_local()
                        || matches!(ip.octets(), [100, 64..=127, _, _])
                })
        })
}

fn personal_mail(word: &str) -> bool {
    let Some((user, domain)) = word.rsplit_once('@') else {
        return false;
    };
    !user.is_empty()
        && !domain.starts_with('.')
        && domain.contains('.')
        && domain != "users.noreply.github.com"
        && word != "noreply@github.com"
        && !matches!(
            domain,
            "example.org" | "example.com" | "example.net" | "example.invalid"
        )
}

fn leak(text: &str, denied: &[String]) -> Option<&'static str> {
    let lower = text.to_lowercase();
    if !denied.is_empty() {
        // Also recognize adjacent quoted components in legacy split-string lists.
        let joined = lower.replace("\", \"", "").replace("\",\"", "");
        if denied
            .iter()
            .any(|item| lower.contains(item) || joined.contains(item))
        {
            return Some("external denylist");
        }
    }
    if detect_secret_pattern(text).is_some() {
        return Some("credential");
    }
    if private_address(&lower) {
        return Some("private network");
    }
    if lower
        .as_bytes()
        .windows(36)
        .any(|w| w[8] == b'-' && Uuid::try_parse_ascii(w).is_ok())
    {
        return Some("session UUID");
    }
    let normalized = lower.replace('\\', "/");
    if ["home", "volumes", "users"]
        .iter()
        .any(|name| normalized.contains(&format!("/{name}/")))
    {
        return Some("workstation path");
    }
    for raw in lower
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.' | '+' | '@'))
    {
        let word = raw.trim_matches('.');
        if personal_mail(word) {
            return Some("personal email");
        }
        if word != "example.internal"
            && !word.ends_with(".example.internal")
            && [".local", ".lan", ".internal"]
                .iter()
                .any(|suffix| word.ends_with(suffix))
        {
            return Some("private hostname");
        }
    }
    None
}

fn check(path: &str, bytes: &[u8], denied: &[String], object: &str) {
    let content = String::from_utf8_lossy(bytes);
    if let Some(kind) = leak(&content, denied) {
        if kind == "external denylist" {
            panic!("hygiene failure: {object}, external denylist");
        }
        for (index, line) in content.lines().enumerate() {
            if let Some(reason) = leak(line, denied) {
                if !known_sample(path, line) {
                    panic!("hygiene failure: {object}, line {}, {reason}", index + 1);
                }
            }
        }
        // Handle matches spanning lines without skipping a whole file.
        let rest = content
            .lines()
            .filter(|line| !known_sample(path, line))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(kind) = leak(&rest, denied) {
            panic!("hygiene failure: {object}, {kind}")
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()
        .expect("git unavailable");
    assert!(output.status.success(), "Git object read failed");
    output.stdout
}

fn check_name(name: &[u8], denied: &[String], object: &str) -> String {
    let path = std::str::from_utf8(name).expect("non-UTF-8 source path");
    check("", name, denied, object);
    let file = path
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        !(matches!(
            file.as_str(),
            ".env" | "auth.json" | "id_rsa" | "id_ed25519"
        ) || file.starts_with(".env.")
            || file.ends_with(".key")
            || file.ends_with(".pem")),
        "credential filename in {object}"
    );
    path.to_owned()
}

#[test]
fn repository_contains_zero_secrets_private_subnets_or_workstation_paths() {
    let repo = root();
    let denied = denylist(&repo, env::var_os("TEAMLOOM_RELEASE").is_some());
    let files = git(
        &repo,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    );
    assert!(!files.is_empty(), "no source files");
    for name in files.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let id = sha256_hex(name);
        let path = check_name(name, &denied, &id);
        let file = repo.join(&path);
        assert!(
            file.parent()
                .expect("parent")
                .canonicalize()
                .expect("parent unavailable")
                .starts_with(&repo),
            "path outside workspace"
        );
        let bytes = if file.is_symlink() {
            fs::read_link(&file)
                .expect("unreadable link")
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else {
            fs::read(file).expect("source unreadable")
        };
        check(&path, &bytes, &denied, &id);
    }
}

#[test]
fn scanner_regressions() {
    for sample in [
        format!("{}{}", "gh", "p_synthetic"),
        format!("runner@{}", "private.test"),
        format!("node.{}", "local"),
        format!("/{}/example", "home"),
        format!("100.{}.7.8", 64),
        format!("172.{}.1.9", 31),
        Uuid::new_v4().to_string(),
    ] {
        assert!(leak(&sample, &[]).is_some());
        assert!(!known_sample(
            "crates/teamloom-core/tests/formal_conformance.rs",
            &sample
        ));
    }
    assert!(leak(r#"["use", "rname"].concat()"#, &["username".into()]).is_some());
    assert_eq!(
        leak(
            "user@example.org worker.example.internal 127.0.0.1 100.128.0.1",
            &[]
        ),
        None
    );
}

#[test]
#[ignore = "run via scripts/check-release-range.sh for an explicit outgoing range"]
fn release_range() {
    let repo = PathBuf::from(env::var_os("TEAMLOOM_RELEASE_REPO").expect("missing repo"))
        .canonicalize()
        .expect("invalid repo");
    let denied = denylist(&repo, true);
    let range = env::var("TEAMLOOM_RELEASE_RANGE").expect("missing range");
    let ids = git(&repo, &["rev-list", &range, "--"]);
    let commits = std::str::from_utf8(&ids).expect("invalid revision list");
    assert!(!commits.is_empty(), "empty release range");
    let mut seen = BTreeSet::new();
    for id in commits.lines() {
        let metadata = git(&repo, &["cat-file", "commit", id]);
        check("", &metadata, &denied, id);
        let raw = String::from_utf8_lossy(&metadata);
        for kind in ["author ", "committer "] {
            let identity = raw
                .lines()
                .take_while(|l| !l.is_empty())
                .find_map(|l| l.strip_prefix(kind))
                .expect("missing identity");
            let address = identity
                .rsplit_once('<')
                .and_then(|(_, s)| s.split_once('>'))
                .map(|(a, _)| a)
                .unwrap_or_default();
            assert!(
                address.ends_with("@users.noreply.github.com") || address == "noreply@github.com",
                "non-public author or committer address in {id}"
            );
        }
        let tree = git(&repo, &["ls-tree", "-rz", "--full-tree", id]);
        for entry in tree.split(|c| *c == 0).filter(|e| !e.is_empty()) {
            let tab = entry
                .iter()
                .position(|b| *b == b'\t')
                .expect("invalid Git tree");
            let header = std::str::from_utf8(&entry[..tab]).expect("invalid tree header");
            let mut fields = header.split_whitespace();
            let object = fields.nth(1);
            assert_eq!(object, Some("blob"), "unsupported Git entry in {id}");
            let oid = fields.next().expect("missing blob ID");
            let path = check_name(&entry[tab + 1..], &denied, oid);
            if seen.insert((path.clone(), oid.to_owned())) {
                check(&path, &git(&repo, &["cat-file", "blob", oid]), &denied, oid);
            }
        }
    }
    eprintln!(
        "Verified {range}: {} commits and {} path/blob pairs",
        commits.lines().count(),
        seen.len()
    );
}
