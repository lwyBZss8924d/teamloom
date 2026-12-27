//! Multi-host heterogeneous AI Engineer CLI daemon composer (`claude`, `agy`, `codex`, `codex-test`,
//! `codex-cloud`, `codex-test-cloud`) across local and SSH hosts using `Tern` or `tmux` multiplexers.

use std::process::{Command, Output, Stdio};

use teamloom_formal::wake::safe_prompt;

use serde::{Deserialize, Serialize};

use crate::error::TeamLoomError;
use crate::guard::validate_identifier;

/// Pin the provider ID across interactive and one-shot Claude launches.
pub(crate) const CLAUDE_MODEL: &str = "claude-opus-5-6";

/// Supported AI Engineer CLI client runtimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientKind {
    /// Claude Code CLI (Opus 5.6, `--effort max`, Ultracode + Code Mode).
    Claude,
    /// Antigravity CLI (`gemini-4-carbon`, `--effort high`).
    Agy,
    /// OpenAI Codex CLI primary profile (`gpt-6.3-astra`, `--effort max`).
    Codex,
    /// OpenAI Codex CLI secondary profile (`codex-test`).
    CodexTest,
    /// OpenAI Codex Cloud remote execution (`codex --cloud exec`).
    CodexCloud,
    /// OpenAI Codex Cloud through the secondary profile.
    CodexTestCloud,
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
            Self::CodexTestCloud => "codex-test-cloud",
        }
    }

    /// Enforce profile-specific cloud routing without falling back to another client.
    pub fn is_cloud(self) -> bool {
        matches!(self, Self::CodexCloud | Self::CodexTestCloud)
    }

    pub(crate) fn executable(self) -> &'static str {
        match self {
            Self::CodexCloud => Self::Codex.as_str(),
            Self::CodexTestCloud => Self::CodexTest.as_str(),
            local => local.as_str(),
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
            "codex-test-cloud" => Ok(Self::CodexTestCloud),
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
    /// Optional cloud environment ID for either Codex Cloud profile.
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
                "{cd_prefix}CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1 claude --model {CLAUDE_MODEL} \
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
        ClientKind::Codex | ClientKind::CodexTest => {
            let client = spec.client.as_str();
            let perm = if allow_permission_bypass {
                " --dangerously-bypass-approvals-and-sandbox"
            } else {
                ""
            };
            let resume_flag = match &spec.session_id {
                Some(sid) => format!(" resume {}", shell_single_quote(sid)),
                None => String::new(),
            };
            format!(
                r#"{cd_prefix}{client} --model gpt-6.3-astra -c 'model_reasoning_effort="max"'{perm}{resume_flag}"#
            )
        }
        ClientKind::CodexCloud | ClientKind::CodexTestCloud => {
            let env_flag = match &spec.cloud_env {
                Some(e) => format!(" --env {}", shell_single_quote(e)),
                None => String::new(),
            };
            format!(
                "{cd_prefix}{} --cloud exec{env_flag}",
                spec.client.executable()
            )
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
        // Tern uses milliseconds for the idle window but seconds for the deadline.
        let idle = format!("idle={idle_ms}");
        let timeout = timeout_ms.div_ceil(1_000).max(1).to_string();
        Ok(Self::terminal(
            transport,
            "tern",
            &["wait", pane_id, "--until", &idle, "--timeout", &timeout],
        )?
        .status
        .success())
    }

    /// Preserve the multiplexer exit status: piping failed capture through a successful
    /// tail command could authorize a wake based on incomplete output.
    pub fn capture_pane(
        &self,
        transport: &HostTransport,
        multiplexer: MultiplexerKind,
        pane_id: &str,
        lines: usize,
    ) -> Result<String, TeamLoomError> {
        validate_identifier("pane_id", pane_id)?;
        let capped = lines.clamp(1, 500);
        let out = match multiplexer {
            MultiplexerKind::Tern => Self::terminal(transport, "tern", &["capture", pane_id])?,
            MultiplexerKind::Tmux => Self::terminal(
                transport,
                "tmux",
                &[
                    "capture-pane",
                    "-p",
                    "-t",
                    pane_id,
                    "-S",
                    &format!("-{capped}"),
                ],
            )?,
        };
        if !out.status.success() {
            return Err(TeamLoomError::Io("terminal capture failed".into()));
        }
        let screen = String::from_utf8(out.stdout)
            .map_err(|_| TeamLoomError::Io("invalid terminal capture".into()))?;
        let start = screen.lines().count().saturating_sub(capped);
        Ok(screen.lines().skip(start).collect::<Vec<_>>().join("\n"))
    }

    /// Deliver a single-line A2A notice only to an empty, idle agent prompt (O2, C13, C14).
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
        self.submit(transport, multiplexer, pane_id, &notice, |_| Ok(true))
    }

    /// The relay verifies its registration and queue immediately before typing and submitting.
    /// Failure after typing deliberately leaves an unsubmitted line for manual reconciliation.
    pub(crate) fn submit(
        &self,
        transport: &HostTransport,
        mux: MultiplexerKind,
        pane: &str,
        text: &str,
        mut authorize: impl FnMut(&str) -> Result<bool, TeamLoomError>,
    ) -> Result<bool, TeamLoomError> {
        for expected in ["", text] {
            if mux == MultiplexerKind::Tern && !self.wait_pane_idle(transport, pane, 500, 2_000)? {
                return Ok(false);
            }
            let Ok(screen) = self.capture_pane(transport, mux, pane, 40) else {
                return Ok(false);
            };
            let Some(history) = prompt_history(&screen, expected) else {
                return Ok(false);
            };
            if !authorize(history)? {
                return Ok(false);
            }
            // The durable reservation can wait for a competing DB writer. Discard the
            // old observation if anything changed while acquiring permission.
            let Ok(latest) = self.capture_pane(transport, mux, pane, 40) else {
                return Ok(false);
            };
            if latest != screen {
                return Ok(false);
            }
            let typing = expected.is_empty();
            let out = match (mux, typing) {
                (MultiplexerKind::Tern, true) => {
                    Self::terminal(transport, "tern", &["send", pane, "text", text])?
                }
                (MultiplexerKind::Tern, false) => {
                    Self::terminal(transport, "tern", &["send", pane, "keys", "Enter"])?
                }
                (MultiplexerKind::Tmux, true) => {
                    Self::terminal(transport, "tmux", &["send-keys", "-t", pane, "-l", text])?
                }
                (MultiplexerKind::Tmux, false) => {
                    Self::terminal(transport, "tmux", &["send-keys", "-t", pane, "Enter"])?
                }
            };
            if !out.status.success() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn terminal(
        transport: &HostTransport,
        tool: &str,
        args: &[&str],
    ) -> Result<Output, TeamLoomError> {
        let mut cmd = match transport {
            HostTransport::Local => {
                let mut cmd = Command::new(tool);
                cmd.args(args);
                cmd
            }
            HostTransport::Ssh { target } => {
                validate_identifier("ssh_target", target)?;
                // SSH hands its command to the remote shell. Tool names are constants.
                let quoted: Vec<_> = args.iter().map(|s| shell_single_quote(s)).collect();
                let mut cmd = Command::new("ssh");
                cmd.args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    "ClearAllForwardings=yes",
                    "-o",
                    "ForwardAgent=no",
                    "-o",
                    "ServerAliveInterval=5",
                    "-o",
                    "ServerAliveCountMax=2",
                    "--",
                    target,
                    &format!("{tool} {}", quoted.join(" ")),
                ]);
                cmd
            }
        };
        cmd.env_remove("TEAMLOOM_TOKEN")
            .env_remove("TEAMLOOM_OPERATOR_TOKEN")
            .stdin(Stdio::null())
            .output()
            .map_err(TeamLoomError::from)
    }
}

/// Check only the current prompt, never an empty prompt in the scrollback.
pub fn is_safe_empty_agent_prompt(captured: &str) -> bool {
    prompt_history(captured, "").is_some()
}

/// Return the history before a complete prompt. Unknown footer or continuation text is a draft.
fn prompt_history<'a>(captured: &'a str, expected: &str) -> Option<&'a str> {
    let lower = captured.to_ascii_lowercase();
    let blocked = [
        "allow this",
        "1. yes",
        "2. no",
        "[y/n]",
        "(y/n)",
        "do you want to proceed",
        "esc to interrupt",
        "esc to cancel",
        "enter to confirm",
        "password:",
        "passphrase:",
    ]
    .iter()
    .any(|m| lower.contains(m));
    let mut tail = captured.trim_end();
    // Agent clients can render a status bar below the editor's closing rule.
    if let Some((top, last)) = tail.rsplit_once('\n') {
        let last = last.trim();
        if last == "? for shortcuts" || last.starts_with("⏵⏵ ") || last.ends_with("context left")
        {
            let (_, divider) = top.rsplit_once('\n')?;
            if !is_rule(divider) {
                return None;
            }
            tail = top;
        }
    }
    if let Some((top, last)) = tail.rsplit_once('\n') {
        if is_rule(last) {
            tail = top.trim_end();
        }
    }
    let mut current = tail;
    loop {
        let (history, line) = current.rsplit_once('\n').unwrap_or(("", current));
        if let Some(input) = line.trim_start().strip_prefix(['❯', '›', '»', '>']) {
            // A bare '>' is also a shell continuation prompt. Require the editor frame.
            if line.trim_start().starts_with('>')
                && !history.lines().next_back().is_some_and(is_rule)
            {
                return None;
            }
            // A prompt-like continuation inside a multiline draft is ambiguous.
            if history
                .lines()
                .rev()
                .take_while(|row| !is_rule(row))
                .any(|row| row.trim_start().starts_with(['❯', '›', '»', '>']))
            {
                return None;
            }
            let wrapped = &tail[current.len()..];
            let exact = if wrapped.is_empty() {
                input.trim_start() == expected
            } else {
                // A soft-wrapped notice may span rows. Never accept extra input.
                format!("{}{}", input.trim_start(), wrapped.replace('\n', "")) == expected
            };
            return safe_prompt(exact, blocked).then_some(history);
        }
        if history.is_empty() {
            return None;
        }
        current = history;
    }
}

pub(crate) fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 9 && line.chars().all(|ch| ch == '─' || ch == '━')
}
