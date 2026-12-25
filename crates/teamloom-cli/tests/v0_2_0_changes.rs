//! A rule for the command line that v0.2.0 (commit 7e5eedf) does not keep.
//!
//! See `crates/teamloom-server/tests/v0_2_0_changes.rs` for the rules of the service.

use std::process::Command;

// Without `--url` the command opens the file of the board itself, also next to a running service. It
// asks for no credential and believes every name: here one caller signs a law for both seats.
#[test]
fn o4_the_command_line_needs_a_credential() {
    let dir = std::env::temp_dir().join(format!("teamloom-findings-{}", std::process::id()));
    let teamloom = |arguments: &str| {
        Command::new(env!("CARGO_BIN_EXE_teamloom"))
            .env_clear()
            .args(["--db".as_ref(), dir.join("board.sqlite").as_os_str()])
            .args(["--shared-dir".as_ref(), dir.join("shared").as_os_str()])
            .args(arguments.split(' '))
            .output()
            .expect("teamloom")
    };
    for seat in ["header --role pm-header", "pair --role pm-pair"] {
        teamloom(&format!(
            "--operator-token key-operator swarm upsert --host h --client claude --team {seat}"
        ));
    }
    let law = teamloom(
        "scrum ratify-law --law-id LAW-01 --version 1 --title Limits --body-en Ten \
         --header-team header --pair-team pair",
    );
    let _ = std::fs::remove_dir_all(&dir);
    let answer = String::from_utf8_lossy(&law.stdout);
    assert!(!law.status.success(), "{answer}");
}
