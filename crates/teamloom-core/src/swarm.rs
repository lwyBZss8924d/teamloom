//! Local-only, explicit execution of a bounded Map-Reduce graph on existing hosts.
//! Worker output stays with the worker. A zero process exit is never a review verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};
use teamloom_formal::planning::{admits_lane, lane_ready};

use crate::guard::{detect_secret_pattern, validate_english_a2a_text, validate_identifier};
use crate::runtime::{shell_single_quote, ClientKind, CLAUDE_MODEL};
use crate::TeamLoomError;

/// Routes are explicit. There is no host discovery, VM creation or credential transfer.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Target {
    /// The CLI host.
    Local,
    /// An existing SSH alias.
    Ssh {
        /// Alias in the operator's SSH configuration.
        target: String,
    },
    /// A preconfigured Google Compute Engine worker.
    Gce {
        /// Cloud project.
        project: String,
        /// Existing instance zone.
        zone: String,
        /// Existing instance name.
        instance: String,
    },
}

/// How the launcher delivers the brief. Neither mode grants client permissions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneMode {
    /// Preserve single-pass behavior for existing plans and isolated reviews.
    #[default]
    Independent,
    /// Use the client's own workflow and delegation settings.
    Native,
}

/// One process with explicit dependency edges.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    /// Stable, unique lane key.
    pub team: String,
    /// Host where the client runs.
    pub target: Target,
    /// Installed client on that host.
    pub client: ClientKind,
    /// Select per task, without inferring intent from team names or dependencies.
    #[serde(default)]
    pub mode: LaneMode,
    /// An operator-selected checkout on that host.
    pub worktree: String,
    /// Optional native session to resume.
    pub session_id: Option<String>,
    /// Required for both Codex Cloud profiles.
    pub cloud_env: Option<String>,
    /// Parent teams whose processes must exit successfully before this one runs.
    #[serde(default)]
    pub needs: Vec<String>,
    /// One English work package, delivered through stdin.
    pub brief_en: String,
}

/// A finite, single-pass job graph. Inputs must be trusted operator specifications.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwarmPlan {
    /// Global process limit in 1..=64.
    pub max_parallel: usize,
    /// Up to 64 distinct teams per target.
    pub lanes: Vec<Lane>,
}

/// Preview safe for operator inspection. Does not include the brief or client output.
#[derive(Debug, Serialize)]
pub struct Launch {
    /// Team served by this invocation.
    pub team: String,
    /// Effective brief policy, including when the plan omitted it.
    pub mode: LaneMode,
    /// Zero-based topological level. Unrelated levels need not wait for one another.
    pub depth: usize,
    /// Dependencies, in plan order.
    pub needs: Vec<String>,
    /// Local working directory. Remote working directories are encoded in argv.
    pub cwd: Option<String>,
    /// Local executable followed by literal arguments.
    pub argv: Vec<String>,
}

/// Process receipts represent delivery to the client only.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The local process returned zero.
    ProcessOk,
    /// Cloud submission succeeded, actual completion still requires independent readback.
    Submitted,
    /// Launch, stdin delivery, or process exit failed.
    Failed,
    /// At least one prerequisite lacked a successful completion.
    Blocked,
}

fn invalid(message: &str) -> TeamLoomError {
    TeamLoomError::InvalidInput(message.to_owned())
}

fn route_id(field: &str, id: &str) -> Result<(), TeamLoomError> {
    if detect_secret_pattern(id).is_some() {
        return Err(invalid("credential pattern in route"));
    }
    validate_identifier(field, id).map_err(|_| invalid("unsafe route identifier"))
}

impl Lane {
    fn launch(&self) -> Result<Launch, TeamLoomError> {
        route_id("team", &self.team)?;
        validate_english_a2a_text("brief_en", &self.brief_en, true)?;
        if self.client.is_cloud() && (self.cloud_env.is_none() || self.session_id.is_some()) {
            return Err(invalid(
                "Codex Cloud requires a cloud_env and a fresh session",
            ));
        }
        if let Some(env) = &self.cloud_env {
            route_id("cloud_env", env)?;
            if !self.client.is_cloud() {
                return Err(invalid("cloud_env applies only to Codex Cloud"));
            }
        }
        if let Some(id) = &self.session_id {
            route_id("session_id", id)?;
        }
        if self.worktree.trim().is_empty()
            || self.worktree.starts_with('-')
            || self.worktree.chars().any(char::is_control)
            || detect_secret_pattern(&self.worktree).is_some()
        {
            return Err(invalid("invalid worktree"));
        }

        let client = match self.client {
            ClientKind::Codex | ClientKind::CodexTest => {
                if let Some(id) = &self.session_id {
                    // Resume inherits the native profile. New-thread-only options fail parsing.
                    vec![self.client.as_str(), "exec", "resume", id, "-"]
                } else {
                    let mut args = vec![self.client.as_str(), "exec"];
                    if self.mode == LaneMode::Independent {
                        args.push("--no-subagents");
                    }
                    args.extend([
                        "--model",
                        "gpt-6.3-astra",
                        "--effort",
                        "max",
                        "--service-tier",
                        "default",
                        "-",
                    ]);
                    args
                }
            }
            ClientKind::CodexCloud | ClientKind::CodexTestCloud => vec![
                self.client.executable(),
                "--cloud",
                "exec",
                "--env",
                self.cloud_env
                    .as_deref()
                    .ok_or_else(|| invalid("missing cloud_env"))?,
                "-",
            ],
            ClientKind::Claude => {
                let mut args = vec![
                    "env",
                    "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1",
                    "claude",
                    "--print",
                    "--model",
                    CLAUDE_MODEL,
                    "--effort",
                    "max",
                    "--settings",
                    r#"{"ultracode":true}"#,
                ];
                if let Some(id) = &self.session_id {
                    args.extend(["--resume", id]);
                }
                args
            }
            ClientKind::Agy => {
                // Keep the prompt out of the SSH script. The sentinel preserves trailing newlines.
                let mut args = vec![
                    "/bin/sh",
                    "-c",
                    r#"brief=$(cat && printf .) && exec agy "$@" --print "${brief%.}""#,
                    "agy",
                    "--model",
                    "gemini-4-carbon",
                    "--effort",
                    "high",
                ];
                if let Some(id) = &self.session_id {
                    args.extend(["--conversation", id]);
                }
                args
            }
        };
        let mut launch = Launch {
            team: self.team.clone(),
            mode: self.mode,
            depth: 0,
            needs: self.needs.clone(),
            cwd: None,
            argv: Vec::new(),
        };
        match &self.target {
            Target::Local => {
                launch.cwd = Some(self.worktree.clone());
                launch.argv = client.into_iter().map(str::to_owned).collect();
                return Ok(launch);
            }
            Target::Ssh { target } => {
                route_id("target", target)?;
                launch.argv = ["ssh", "-T", "-o", "BatchMode=yes", target]
                    .map(String::from)
                    .into();
            }
            Target::Gce {
                project,
                zone,
                instance,
            } => {
                for (field, value) in [("project", project), ("zone", zone), ("instance", instance)]
                {
                    route_id(field, value)?;
                }
                launch.argv = [
                    "gcloud",
                    "compute",
                    "ssh",
                    instance,
                    "--zone",
                    zone,
                    "--project",
                    project,
                    "--quiet",
                    "--command",
                ]
                .map(String::from)
                .into();
            }
        }
        let command = client
            .into_iter()
            .map(shell_single_quote)
            .collect::<Vec<_>>()
            .join(" ");
        launch.argv.push(format!(
            "cd {} && exec {command}",
            shell_single_quote(&self.worktree)
        ));
        if matches!(self.target, Target::Gce { .. }) {
            launch
                .argv
                .extend(["--", "-T", "-o", "BatchMode=yes"].map(String::from));
        }
        Ok(launch)
    }

    fn run(&self, launch: &Launch) -> std::io::Result<ExitStatus> {
        let mut command = Command::new(&launch.argv[0]);
        command.args(&launch.argv[1..]);
        if let Some(worktree) = &launch.cwd {
            command.current_dir(worktree);
        }
        // Inherit the operator's local routing and CLI home, never the control plane credentials.
        command.env_clear();
        for key in [
            "HOME",
            "USER",
            "PATH",
            "SHELL",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TERM",
            "TMPDIR",
            "SSH_AUTH_SOCK",
            "CLOUDSDK_CONFIG",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let sent = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("stdin unavailable"))
            .and_then(|mut input| {
                if launch.mode == LaneMode::Independent {
                    input.write_all(
                        b"Use no workflows or subagents. Complete a single independent pass.\n",
                    )?;
                }
                input.write_all(self.brief_en.as_bytes())
            });
        let exit = child.wait()?;
        sent.map(|()| exit)
    }
}

impl SwarmPlan {
    /// Validate the entire graph and all host routes before launching any process.
    pub fn preview(&self) -> Result<Vec<Launch>, TeamLoomError> {
        if self.lanes.is_empty() {
            return Err(invalid("no lanes"));
        }
        let mut hosts = BTreeMap::new();
        let mut teams = BTreeSet::new();
        let mut sessions = BTreeSet::new();
        let mut launches = Vec::new();
        for lane in &self.lanes {
            let count = hosts.entry(&lane.target).or_insert(0);
            let duplicate_session = lane
                .session_id
                .as_ref()
                .is_some_and(|id| !sessions.insert((&lane.target, lane.client.as_str(), id)));
            if !admits_lane(*count, self.max_parallel, duplicate_session) {
                return Err(invalid(
                    "expected distinct sessions, at most 64 teams per host and 1..=64 parallel processes",
                ));
            }
            *count += 1;
            if !teams.insert(&lane.team)
                || lane.needs.iter().collect::<BTreeSet<_>>().len() != lane.needs.len()
            {
                return Err(invalid("duplicate team or dependency"));
            }
            launches.push(lane.launch()?);
        }
        let mut depths = BTreeMap::new();
        while depths.len() < launches.len() {
            let before = depths.len();
            for lane in &mut launches {
                if depths.contains_key(&lane.team) {
                    continue;
                }
                let prior: Vec<usize> = lane
                    .needs
                    .iter()
                    .filter_map(|k| depths.get(k).copied())
                    .collect();
                if lane_ready(lane.needs.len(), prior.len(), 0, self.max_parallel) {
                    lane.depth = prior.into_iter().max().map_or(0, |n| n + 1);
                    depths.insert(lane.team.clone(), lane.depth);
                }
            }
            if before == depths.len() {
                return Err(invalid("cycle or missing prerequisite"));
            }
        }
        launches.sort_by_key(|lane| lane.depth);
        Ok(launches)
    }

    /// Explicit opt-in. Launch only ready lanes and collect process-level outcomes.
    /// No automatic retries, nested reviews, cloud provisioning or remote HTTP execution.
    pub fn execute(&self) -> Result<BTreeMap<String, Outcome>, TeamLoomError> {
        let mut pending = self.preview()?;
        let by_team: BTreeMap<_, _> = self.lanes.iter().map(|l| (l.team.as_str(), l)).collect();
        std::thread::scope(|scope| {
            let (sender, receiver) = mpsc::channel();
            let mut results = BTreeMap::new();
            let mut running = 0;
            loop {
                let mut i = 0;
                while i < pending.len() && running < self.max_parallel {
                    let job = &pending[i];
                    let succeeded = job
                        .needs
                        .iter()
                        .filter(|k| results.get(*k) == Some(&Outcome::ProcessOk))
                        .count();
                    if !lane_ready(job.needs.len(), succeeded, running, self.max_parallel) {
                        i += 1;
                        continue;
                    }
                    let job = pending.remove(i);
                    let lane = by_team[job.team.as_str()];
                    let tx = sender.clone();
                    scope.spawn(move || {
                        let outcome = match lane.run(&job) {
                            Ok(exit) if exit.success() && lane.client.is_cloud() => {
                                Outcome::Submitted
                            }
                            Ok(exit) if exit.success() => Outcome::ProcessOk,
                            _ => Outcome::Failed,
                        };
                        let _ = tx.send((job.team, outcome));
                    });
                    running += 1;
                }
                if running == 0 {
                    break;
                }
                let (name, result) = receiver
                    .recv()
                    .map_err(|_| TeamLoomError::Io("worker disconnected".into()))?;
                results.insert(name, result);
                running -= 1;
            }
            for job in pending {
                results.insert(job.team, Outcome::Blocked);
            }
            Ok(results)
        })
    }
}
