//! A rule about terminals that v0.2.0 (commit 7e5eedf) does not keep.
//!
//! Copy the file to crates/teamloom-core/tests/. The test is alone in this file, because it changes
//! the search path of its process: the tools "tern" and "tmux" are replaced by small scripts.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use teamloom_core::runtime::{HostTransport, MultiplexerKind, RuntimeController};

/// tmux is not asked anything, and Tern only whether the pane is quiet. A pane that shows a
/// question is quiet, so the text of the wake and an Enter answer it.
#[test]
fn o2_a_wake_never_answers_a_dialog() {
    let folder = std::env::temp_dir().join(format!("teamloom-terminal-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("folder");
    let typed = folder.join("typed.txt");
    let screen = "Allow this command? 1. Yes 2. No";
    let script = format!(
        "#!/bin/sh\ncase $1 in\ncapture*) echo '{screen}' ;;\nsend*) echo \"$@\" >> '{}' ;;\nesac\n",
        typed.display()
    );
    for tool in ["tern", "tmux"] {
        fs::write(folder.join(tool), &script).expect("tool");
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(folder.join(tool), mode).expect("mode");
    }
    std::env::set_var("PATH", format!("{}:/usr/bin:/bin", folder.display()));
    let (local, terminal) = (HostTransport::Local, RuntimeController);
    let mut answered = Vec::new();
    for tool in [MultiplexerKind::Tern, MultiplexerKind::Tmux] {
        let shown = terminal.capture_pane(&local, tool, "pane-1", 5);
        assert_eq!(shown.expect("screen").trim(), screen);
        let _ = terminal.inject_wake_notice(&local, tool, "pane-1", "author", "header", "msg-1");
        if let Ok(text) = fs::read_to_string(&typed) {
            answered.push(text);
            fs::remove_file(&typed).expect("remove");
        }
    }
    let _ = fs::remove_dir_all(&folder);
    assert!(answered.is_empty(), "typed into the dialog: {answered:#?}");
}
