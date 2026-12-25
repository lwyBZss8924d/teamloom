//! Multi-host heterogeneous AI Engineer CLI daemon composer (`claude`, `agy`, `codex`, `codex-test`,
//! `codex-cloud`) across local and SSH hosts using `Tern` or `tmux` multiplexers.

use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::TeamLoomError;
use crate::guard::validate_identifier;

/// Supported AI Engineer CLI client runtimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientKind {
    /// Claude Code CLI (`opus-5.6`, `--effort max`, Ultracode + Code Mode).
    Claude,
    /// Antigravity CLI (`gemini-4-carbon`, `--effort high`).
    Agy,
    /// OpenAI Codex CLI primary profile (`gpt-6.3-astra`, `--effort max`).
    Codex,
    /// OpenAI Codex CLI secondary profile (`codex-test`).
    CodexTest,
    /// OpenAI Codex Cloud remote execution (`codex cloud exec`).
    CodexCloud,
}

impl ClientKind {
    /// Canonical lowercase CLI label stored in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::CodexTest => "codex-test",
            Self::CodexCloud => "codex-cloud",
        }
    }

    /// Parse a client kind string.
    pub fn parse(raw: &str) -> Result<Self, TeamLoomError> {
        match raw {
            "claude" => Ok(Self::Claude),
            "agy" => Ok(Self::Agy),
            "codex" => Ok(Self::Codex),
            "codex-test" => Ok(Self::CodexTest),
            "codex-cloud" => Ok(Self::CodexCloud),
            other => Err(TeamLoomError::InvalidInput(format!(
                "unsupported AI engineer client '{other}'"
            ))),
        }
    }
}

/// Host execution transport (`Local` vs `Ssh`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HostTransport {
    /// Run directly on the current host.
    Local,
    /// Run remotely over non-interactive SSH (`ssh -T -o BatchMode=yes <target>`).
    Ssh {
        /// SSH destination host alias or `user@host`.
        target: String,
    },
}

/// Terminal multiplexer managing background daemon threads on a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MultiplexerKind {
    /// Native Tern terminal daemon (`tern` CLI).
    Tern,
    /// `tmux` detached session/pane fallback.
    Tmux,
}

/// Specification for launching or resuming a persistent team daemon thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonLaunchSpec {
    /// Unique team identifier (`^[A-Za-z0-9][A-Za-z0-9._:-]{0,99}$`).
    pub team_name: String,
    /// Logical host name.
    pub host_name: String,
    /// Transport used to reach the target host.
    pub transport: HostTransport,
    /// Multiplexer backend on the target host.
    pub multiplexer: MultiplexerKind,
    /// Heterogeneous AI Engineer CLI kind.
    pub client: ClientKind,
    /// Confined worktree path on the target host.
    pub worktree_dir: String,
    /// Optional session UUID for deterministic `--session-id` or `--resume`.
    pub session_id: Option<String>,
    /// Optional cloud environment ID for `codex-cloud`.
    pub cloud_env: Option<String>,
}

/// Shell-quote a single argument with single-quote escaping (`'` -> `'\''`).
pub fn shell_single_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Construct the canonical CLI invocation for `spec` with permission prompts preserved (`O7`).
pub fn build_cli_launch_command(spec: &DaemonLaunchSpec) -> Result<String, TeamLoomError> {
    build_cli_launch_command_with_policy(spec, false)
}

/// Construct the canonical CLI invocation for `spec`, enabling permission-bypass flags ONLY when
/// explicitly authorized by operator configuration (`allow_permission_bypass == true`).
pub fn build_cli_launch_command_with_policy(
    spec: &DaemonLaunchSpec,
    allow_permission_bypass: bool,
) -> Result<String, TeamLoomError> {
    validate_identifier("team_name", &spec.team_name)?;
    if let Some(sid) = &spec.session_id {
        validate_identifier("session_id", sid)?;
    }
    if let Some(env_id) = &spec.cloud_env {
        validate_identifier("cloud_env", env_id)?;
    }

    let cd_prefix = format!("cd {} && ", shell_single_quote(&spec.worktree_dir));
    let cmd = match spec.client {
        ClientKind::Claude => {
            let perm = if allow_permission_bypass {
                " --dangerously-skip-permissions"
            } else {
                ""
            };
            let sid_flag = match &spec.session_id {
                Some(sid) => format!(" --resume {}", shell_single_quote(sid)),
                None => String::new(),
            };
            format!(
                "{cd_prefix}CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1 claude --model opus-5.6 \
                 --effort max{perm} \
                 --settings '{{\"ultracode\":true}}' \
                 --exclude-dynamic-system-prompt-sections{sid_flag}"
            )
        }
        ClientKind::Agy => {
            let perm = if allow_permission_bypass {
                " --dangerously-skip-permissions"
            } else {
                ""
            };
            let conv_flag = match &spec.session_id {
                Some(sid) => format!(" --resume {}", shell_single_quote(sid)),
                None => String::new(),
            };
            format!("{cd_prefix}agy --model gemini-4-carbon --effort high{perm}{conv_flag}")
        }
        ClientKind::Codex => {
            let perm = if allow_permission_bypass {
                " --dangerously-bypass-approvals-and-sandbox"
            } else {
                ""
            };
            let resume_flag = match &spec.session_id {
                Some(sid) => format!(" --resume {}", shell_single_quote(sid)),
                None => String::new(),
            };
            format!("{cd_prefix}codex --model gpt-6.3-astra --effort max{perm}{resume_flag}")
        }
        ClientKind::CodexTest => {
            let perm = if allow_permission_bypass {
                " --dangerously-bypass-approvals-and-sandbox"
            } else {
                ""
            };
            let resume_flag = match &spec.session_id {
                Some(sid) => format!(" --resume {}", shell_single_quote(sid)),
                None => String::new(),
            };
            format!("{cd_prefix}codex-test --model gpt-6.3-astra --effort max{perm}{resume_flag}")
        }
        ClientKind::CodexCloud => {
            let env_flag = match &spec.cloud_env {
                Some(e) => format!(" --env {}", shell_single_quote(e)),
                None => String::new(),
            };
            format!("{cd_prefix}codex cloud exec{env_flag}")
        }
    };
    Ok(cmd)
}

/// Build a single-line, injection-safe terminal wakeup notice (`C14`, `N7`).
///
/// Only Verus-validated identifiers (`team_name`, `msg_id`, `sender_team`) are interpolated;
/// untrusted subject/body text is NEVER pasted into a live terminal pane (`C14`)!
pub fn build_wake_notice(
    recipient_team: &str,
    sender_team: &str,
    msg_id: &str,
) -> Result<String, TeamLoomError> {
    validate_identifier("recipient_team", recipient_team)?;
    validate_identifier("sender_team", sender_team)?;
    validate_identifier("msg_id", msg_id)?;
    Ok(format!(
        "[TEAMLOOM-A2A] unread msg_id={msg_id} from={sender_team} for={recipient_team}; \
         run: teamloom a2a inbox --team {recipient_team} --unread --json"
    ))
}

/// Live terminal multiplexer adapter for `Tern` and `tmux` across local and SSH hosts.
#[derive(Clone, Debug, Default)]
pub struct RuntimeController;

impl RuntimeController {
    /// Wait for a Tern pane to become idle for `idle_ms` within `timeout_ms`.
    pub fn wait_pane_idle(
        &self,
        transport: &HostTransport,
        pane_id: &str,
        idle_ms: u64,
        timeout_ms: u64,
    ) -> Result<bool, TeamLoomError> {
        validate_identifier("pane_id", pane_id)?;
        let remote_cmd = format!(
            "tern wait {} --until idle={} --timeout {}",
            shell_single_quote(pane_id),
            idle_ms,
            timeout_ms
        );
        let status = Self::run_shell(transport, &remote_cmd)?.status.success();
        Ok(status)
    }

    /// Capture the last `lines` of terminal output from `pane_id`.
    pub fn capture_pane(
        &self,
        transport: &HostTransport,
        multiplexer: MultiplexerKind,
        pane_id: &str,
        lines: usize,
    ) -> Result<String, TeamLoomError> {
        validate_identifier("pane_id", pane_id)?;
        let capped = lines.clamp(1, 500);
        let remote_cmd = match multiplexer {
            MultiplexerKind::Tern => format!(
                "tern capture {} | tail -n {}",
                shell_single_quote(pane_id),
                capped
            ),
            MultiplexerKind::Tmux => format!(
                "tmux capture-pane -p -t {} -S -{}",
                shell_single_quote(pane_id),
                capped
            ),
        };
        let out = Self::run_shell(transport, &remote_cmd)?;
        if !out.status.success() {
            return Err(TeamLoomError::Io(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Deliver a busy-safe single-line A2A wakeup notice into `pane_id` (`O2`, `C13`, `C14`).
    ///
    /// Inspects the captured screen before typing and refuses (`Ok(false)`) whenever the pane
    /// displays an approval/confirmation dialog, is actively executing, or lacks an empty agent
    /// input prompt (`❯` or `>`).
    pub fn inject_wake_notice(
        &self,
        transport: &HostTransport,
        multiplexer: MultiplexerKind,
        pane_id: &str,
        recipient_team: &str,
        sender_team: &str,
        msg_id: &str,
    ) -> Result<bool, TeamLoomError> {
        let notice = build_wake_notice(recipient_team, sender_team, msg_id)?;
        validate_identifier("pane_id", pane_id)?;
        let screen = match self.capture_pane(transport, multiplexer, pane_id, 20) {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        if !is_safe_empty_agent_prompt(&screen) {
            return Ok(false);
        }
        if multiplexer == MultiplexerKind::Tern
            && !self.wait_pane_idle(transport, pane_id, 500, 2_000)?
        {
            return Ok(false);
        }
        let remote_cmd = match multiplexer {
            MultiplexerKind::Tern => format!(
                "tern send {} text {} && tern send {} keys Enter",
                shell_single_quote(pane_id),
                shell_single_quote(&notice),
                shell_single_quote(pane_id)
            ),
            MultiplexerKind::Tmux => format!(
                "tmux send-keys -t {} -l {} && tmux send-keys -t {} Enter",
                shell_single_quote(pane_id),
                shell_single_quote(&notice),
                shell_single_quote(pane_id)
            ),
        };
        let out = Self::run_shell(transport, &remote_cmd)?;
        Ok(out.status.success())
    }

    fn run_shell(
        transport: &HostTransport,
        script: &str,
    ) -> Result<std::process::Output, TeamLoomError> {
        match transport {
            HostTransport::Local => Command::new("/bin/sh")
                .args(["-c", script])
                .output()
                .map_err(TeamLoomError::from),
            HostTransport::Ssh { target } => {
                validate_identifier("ssh_target", target)?;
                Command::new("ssh")
                    .args(["-T", "-o", "BatchMode=yes", target, script])
                    .output()
                    .map_err(TeamLoomError::from)
            }
        }
    }
}

/// Verify that captured terminal lines show an idle empty agent prompt (`❯` or `>`) and NEVER
/// an approval/confirmation dialog or active turn (`O2`).
pub fn is_safe_empty_agent_prompt(captured: &str) -> bool {
    let lower = captured.to_ascii_lowercase();
    let dialog_markers = [
        "allow this",
        "1. yes",
        "2. no",
        "[y/n]",
        "(y/n)",
        "do you want to proceed",
        "esc to interrupt",
        "password:",
        "passphrase:",
    ];
    if dialog_markers.iter().any(|m| lower.contains(m)) {
        return false;
    }
    captured.lines().any(|line| {
        let trimmed = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{00a0}');
        trimmed == "❯" || trimmed == ">"
    })
}
