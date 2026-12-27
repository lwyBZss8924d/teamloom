//! `teamloom` command-line interface for PM governance, Multi-Host Swarm orchestration,
//! Duplex A2A messaging, Symphony pools, Durable tasks, and Scrum Kanban management.
//!
//! Per specification rules `O4` and `O8`, the CLI contains zero duplicate governance rules: every
//! stateful command routes through the authenticated `teamloom-server` HTTP layer—either over TCP
//! (`--url http://host:port`) or via an in-process Axum router (`--db <path>`).

mod reconcile;

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request};
use axum::Router;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use teamloom_core::runtime::{
    build_cli_launch_command_with_policy, ClientKind, DaemonLaunchSpec, HostTransport,
    MultiplexerKind,
};
use teamloom_core::store::{AttachmentRef, SendA2aRequest, TeamLoomStore};
use teamloom_core::TeamLoomError;
use teamloom_formal::kanban_cas::KanbanCardState;
use teamloom_symphony::{KanbanCard, WorkflowPolicy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

#[derive(Parser)]
#[command(
    name = "teamloom",
    version,
    about = "teamloom: a PM control plane for persistent multi-host agent teams, with duplex A2A and Verus-verified delivery rules."
)]
struct Cli {
    /// Optional remote `teamloom server` base URL (e.g. `http://127.0.0.1:47492`) for multi-host client mode.
    #[arg(long, env = "TEAMLOOM_URL")]
    url: Option<String>,
    /// Per-seat or operator Bearer token (`hide_env_values = true` prevents `--help` leakage).
    #[arg(long, env = "TEAMLOOM_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Path to SQLite WAL state database (used by `server` or in-process service mode when `--url` is unset).
    #[arg(long, default_value = ".teamloom/state.sqlite", env = "TEAMLOOM_DB")]
    db: PathBuf,
    /// Path to confined shared cross-host artifact workspace.
    #[arg(long, default_value = ".teamloom/shared", env = "TEAMLOOM_SHARED_DIR")]
    shared_dir: PathBuf,
    /// Operator Bearer token used to bootstrap `server` or authenticate operator actions.
    #[arg(long, env = "TEAMLOOM_OPERATOR_TOKEN", hide_env_values = true)]
    operator_token: Option<String>,
    /// Pin writes to the exact epoch returned by status; stale terms fail with HTTP 409.
    #[arg(
        long,
        alias = "leader-epoch",
        global = true,
        env = "TEAMLOOM_EXPECTED_EPOCH"
    )]
    expected_epoch: Option<u64>,
    /// Authoritative local bare Git path for the server or --db mode.
    #[arg(long, global = true, env = "TEAMLOOM_GIT_DIR", hide_env_values = true)]
    git_dir: Option<PathBuf>,
    /// Emit structured JSON output (default output format of `teamloom`).
    #[arg(long, global = true, default_value_t = false)]
    json: bool,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the authenticated Axum HTTP control plane and `/board` Kanban cockpit.
    Server {
        /// Bind `host:port` (defaults to loopback `127.0.0.1:47492`).
        #[arg(long, default_value = "127.0.0.1:47492", env = "TEAMLOOM_BIND")]
        bind: SocketAddr,
        /// Explicitly authorize binding a non-loopback LAN interface without TLS (rule `O4`).
        #[arg(long, default_value_t = false, env = "TEAMLOOM_ALLOW_INSECURE_LAN")]
        allow_insecure_lan: bool,
        /// Permit direct loopback and RFC 1918 peers to read the redacted board without pairing.
        #[arg(long)]
        allow_unauthenticated_lan_board: bool,
        /// Separate GET/HEAD viewer. This requires loopback control API and explicit LAN policy.
        #[arg(long, requires = "allow_unauthenticated_lan_board")]
        board_bind: Option<SocketAddr>,
        /// Extra viewer Host header including port (repeatable).
        #[arg(long, requires = "board_bind")]
        board_host: Vec<String>,
        /// Refuse to bootstrap a missing database during a move.
        #[arg(long)]
        require_existing: bool,
        /// Reject unpinned operator mutations; seat requests keep their existing authorization.
        #[arg(long, env = "TEAMLOOM_REQUIRE_OPERATOR_EPOCH")]
        require_operator_epoch: bool,
        /// Require a matching native seat session when recording reviews.
        #[arg(long)]
        require_review_session: bool,
        /// Opt in to draft-safe Tern delivery and recovery using a trusted JSON route list.
        #[arg(long)]
        wake_config: Option<PathBuf>,
        /// Dedicated credential for repository facts. Disables operator impersonation of that feed.
        #[arg(long, env = "TEAMLOOM_REPOSITORY_TOKEN", hide_env_values = true)]
        repository_token: Option<String>,
    },
    /// Inspect complete multi-host swarm, Kanban, Symphony, A2A, laws, and PR circuit telemetry.
    Status,
    /// Aggregate observed PR cycle time and review evidence for linked sprints.
    Retro,
    /// Read append-only audit events after `--since`.
    Events {
        #[arg(long, default_value_t = 0)]
        since: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Manage 12-hex one-time browser pairing for the read-only `/board` Kanban viewer.
    Board {
        #[command(subcommand)]
        action: BoardAction,
    },
    /// Manage multi-host heterogeneous AI Engineer daemon seats and fenced PM handoffs.
    Swarm {
        #[command(subcommand)]
        action: SwarmAction,
    },
    /// Operate the English-only Duplex Hybrid-A2A-Queue.
    A2a {
        #[command(subcommand)]
        action: A2aAction,
    },
    /// Upload or download SHA-256-verified cross-host shared artifacts.
    Workspace {
        #[command(subcommand)]
        action: WorkspaceAction,
    },
    /// Operate Anti-Trap PR Gate-Loop Circuit Breakers and Bilateral Constitutional Laws.
    Scrum {
        #[command(subcommand)]
        action: ScrumAction,
    },
    /// Operate compare-and-set Scrum Kanban sprints and cards (`LAW-03`).
    Kanban {
        #[command(subcommand)]
        action: KanbanAction,
    },
    /// Operate Symphony capacity pools and 7-phase work items.
    Symphony {
        #[command(subcommand)]
        action: SymphonyAction,
    },
    /// Operate durable parked tasks and typed wake signals.
    Durable {
        #[command(subcommand)]
        action: DurableAction,
    },
    /// Parse and validate a `WORKFLOW.md` Symphony policy file.
    WorkflowCheck {
        #[arg(long, default_value = "WORKFLOW.md")]
        path: PathBuf,
    },
    /// Run a replay-safe Map-Reduce `/dynamic-teamwork` plan from a JSON specification file.
    DynamicTeamwork {
        #[arg(long)]
        plan_file: PathBuf,
    },
}

#[derive(Subcommand)]
enum BoardAction {
    /// Read the redacted viewer without sending credentials or opening the control database.
    View {
        /// Direct viewer origin. This never inherits the control endpoint.
        #[arg(long, env = "TEAMLOOM_VIEWER_URL")]
        viewer_url: String,
    },
    /// Generate a fresh 12-hex pairing code.
    Pair,
    /// Approve a 12-hex pairing code and print the read-only browser session token.
    Approve { code: String },
}

#[derive(Subcommand)]
enum SwarmAction {
    /// Preview a trusted local JSON job graph. No process launches unless --execute is given.
    /// Set each lane's mode to native for client autonomy or independent (default) for one pass.
    Plan {
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        execute: bool,
    },
    /// List registered seats with normalized quota-cooldown states.
    List,
    /// Register or update a daemon seat.
    Upsert {
        #[arg(long)]
        team: String,
        #[arg(long)]
        role: String,
        #[arg(long)]
        host: String,
        #[arg(long)]
        client: String,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long)]
        pane_id: Option<String>,
        #[arg(long)]
        worktree: Option<String>,
        #[arg(long)]
        quota_until: Option<String>,
        #[arg(long)]
        seat_token: Option<String>,
    },
    /// Atomically hand off `pm-header` or `pm-pair` with monotonic fencing epoch bump.
    Handoff {
        #[arg(long)]
        role: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        initiator: Option<String>,
    },
    /// Render the non-interactive heterogeneous CLI launch command for a seat.
    LaunchCmd {
        #[arg(long)]
        team: String,
        #[arg(long)]
        host: String,
        #[arg(long)]
        client: String,
        #[arg(long)]
        worktree: String,
        #[arg(long)]
        session_id: Option<String>,
        #[arg(long)]
        cloud_env: Option<String>,
        #[arg(long, default_value_t = false)]
        allow_permission_bypass: bool,
    },
}

#[derive(Subcommand)]
enum A2aAction {
    /// Print up to twenty unread sequence numbers. No lease or message text.
    Notice,
    /// Enqueue a validated English-only Duplex A2A envelope (`--body-file` prevents shell expansion).
    Send {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        to_role: Option<String>,
        #[arg(long, default_value = "dispatch")]
        kind: String,
        #[arg(long)]
        in_reply_to: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        body_file: PathBuf,
        #[arg(long)]
        attachments_file: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        wake: bool,
    },
    /// Pull inbox messages for a seat (including role-seat mail for active `pm-header`/`pm-pair`).
    Inbox {
        #[arg(long)]
        team: String,
        #[arg(long, default_value_t = false)]
        unread: bool,
        #[arg(long)]
        lease_ms: Option<u64>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Explicitly acknowledge a non-dispatch A2A message as its authorized recipient.
    Ack {
        #[arg(long)]
        msg_id: String,
        #[arg(long)]
        team: String,
    },
}

#[derive(Subcommand)]
enum WorkspaceAction {
    /// Check a resource against open cards. A conflict returns a nonzero exit code.
    CheckCleanable {
        #[arg(long)]
        resource: String,
    },
    /// Upload an immutable UTF-8 artifact into the confined shared workspace.
    Put {
        #[arg(long)]
        rel_path: String,
        #[arg(long)]
        file: PathBuf,
    },
    /// Fetch and optionally digest-verify a shared workspace artifact.
    Get {
        #[arg(long)]
        rel_path: String,
        #[arg(long)]
        expected_sha256: Option<String>,
    },
}

#[derive(Subcommand)]
enum ScrumAction {
    /// List all tracked PR circuits.
    List,
    /// Register a PR using a server-side bare Git repo or --diff-file.
    Register {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        caller_team: Option<String>,
        #[arg(long)]
        owner: String,
        #[arg(long, requires = "delivery_team")]
        verifier_team: Option<String>,
        #[arg(long, requires = "verifier_team")]
        delivery_team: Option<String>,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        base_sha: String,
        #[arg(long)]
        diff_file: Option<PathBuf>,
        #[arg(long)]
        max_objections: Option<u32>,
    },
    /// Import a GitHub PR snapshot through gh. Only --publish writes to GitHub.
    Reconcile {
        /// GitHub owner/name for the server's pre-populated bare repository.
        #[arg(long)]
        repo: String,
        #[arg(long)]
        pr: u32,
        /// Explicitly publish a teamloom/review status on the observed commit.
        #[arg(long)]
        publish: bool,
        /// Supply a tracked permit ID to report a positively observed GitHub queue entry.
        #[arg(long)]
        permit_id: Option<String>,
    },
    /// Report the current repository target branch independently of any PR.
    ObserveTarget {
        #[arg(long)]
        target_tip_sha: String,
    },
    /// Synchronize observed PR head, base, and diff (operator / repo-sync).
    SyncHead {
        #[arg(long)]
        pr: u32,
        /// Also report the authoritative target, independently of this PR's tested base.
        #[arg(long)]
        target_tip_sha: Option<String>,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        base_sha: String,
        #[arg(long)]
        diff_file: Option<PathBuf>,
    },
    /// Record CI rollup for a PR head commit (operator / repo-sync).
    Ci {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        state: String,
    },
    /// Record an independent verifier or delivery review verdict.
    Review {
        #[arg(long)]
        pr: u32,
        #[arg(long, default_value_t = false)]
        delivery: bool,
        /// Explicitly select the verifier gate (the default).
        #[arg(long, conflicts_with = "delivery")]
        verifier: bool,
        #[arg(long)]
        reviewer: String,
        /// Observed native identity of the current reviewer.
        #[arg(long, env = "TEAMLOOM_SESSION_ID", hide_env_values = true)]
        session_id: Option<String>,
        #[arg(long)]
        patch_hash: String,
        #[arg(long)]
        verdict: String,
        /// SHA-256 of the whole-patch review report. Reuse only for retries.
        #[arg(long, alias = "report-sha256", conflicts_with = "report_file")]
        report: Option<String>,
        /// Hash a local whole-patch report. Only the digest goes on the wire.
        #[arg(long)]
        report_file: Option<PathBuf>,
    },
    /// Grant one single-round Judge (`pm-pair`) objection override on a tripped PR circuit.
    JudgeGrant {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        caller_team: String,
        #[arg(long)]
        rationale: String,
    },
    /// Waive a standing verifier Hold on an exact patch hash as Judge (`pm-pair`).
    JudgeAcceptResiduals {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        caller_team: String,
        #[arg(long)]
        patch_hash: String,
        #[arg(long)]
        rationale: String,
    },
    /// Request a 4-eye merge permit for a green PR circuit.
    MergePermit {
        /// Refuse the request if the reviewed head has moved.
        #[arg(long)]
        head_sha: Option<String>,
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        requester_team: Option<String>,
    },
    /// Report an unmerged attempt. Only not_merged releases the exact permit.
    MergeResult {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        permit_id: String,
        #[arg(long,value_parser=["queued","not_merged"])]
        result: String,
    },
    /// Record an observed repository merge commit (operator / repo-sync).
    ObserveMerge {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        merge_sha: String,
    },
    /// List bilaterally ratified constitutional laws.
    Laws,
    /// Submit seat consent toward bilateral ratification of a constitutional law.
    RatifyLaw {
        #[arg(long)]
        law_id: String,
        #[arg(long)]
        version: u32,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body_en: String,
        #[arg(long)]
        header_team: String,
        #[arg(long)]
        pair_team: String,
    },
    /// Evaluate merge readiness and tripped circuits across a sprint scope (`/pm-scrum`).
    Cycle {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        pm_header: String,
    },
}

#[derive(Subcommand)]
enum KanbanAction {
    /// List all Kanban sprints or just one project's sprints.
    List {
        #[arg(long)]
        project: Option<String>,
    },
    /// Bind existing sprints to a project or permanently freeze it (operator).
    Project {
        #[arg(long)]
        project: String,
        /// Existing scope. Repeat to bind several scopes in a single operation.
        #[arg(long = "scope", required_unless_present = "freeze")]
        scopes: Vec<String>,
        /// Seal this project against further writes, including membership changes.
        #[arg(long)]
        freeze: bool,
    },
    /// Upsert a single Kanban card in a sprint board.
    UpsertCard {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        card_id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        state: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        pr: Option<u32>,
        #[arg(long)]
        points: Option<u32>,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long)]
        evidence: Option<String>,
        #[arg(long)]
        blocker: Option<String>,
        /// Repeat for each volume name or canonical path that must survive cleanup.
        #[arg(long = "pin")]
        pinned_resources: Vec<String>,
        #[arg(long)]
        expected_version: Option<u64>,
        #[arg(long)]
        actor: String,
    },
    /// Batch-apply a JSON array of `KanbanCard` items onto a sprint scope.
    ApplyBatch {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        cards_file: PathBuf,
        #[arg(long)]
        expected_version: Option<u64>,
        #[arg(long)]
        actor: String,
    },
}

#[derive(Subcommand)]
enum SymphonyAction {
    /// Show actual quota usage and reservations by execution pool.
    Pools,
    /// Preview the next eligible offer and blockers without reserving any slots.
    Next,
    /// Current sprint progress, ordered by most recent update time.
    EvoTrend,
    /// Upsert a Symphony capacity pool from JSON (operator).
    UpsertPool {
        #[arg(long)]
        file: PathBuf,
    },
    /// Register a Symphony plan or read its current state by replaying the original JSON (operator).
    UpsertIssue {
        #[arg(long)]
        file: PathBuf,
    },
    /// Attach one PR or adjust a weight before the first claim (operator).
    EditIssue {
        #[arg(long)]
        issue_id: String,
        #[arg(long)]
        expected_version: u64,
        #[arg(long)]
        linked_pr: Option<u32>,
        #[arg(long)]
        weight_points: Option<u32>,
    },
    /// Claim a Symphony work item under capacity & lease guards.
    Claim {
        #[arg(long)]
        issue_id: String,
        #[arg(long)]
        holder_team: String,
        #[arg(long, default_value_t = 1_800_000)]
        lease_ms: u64,
    },
    /// Complete the active Symphony phase on an issue.
    CompletePhase {
        #[arg(long)]
        issue_id: String,
        #[arg(long)]
        expected_version: u64,
    },
    /// Accept an issue in `Accept` phase as a distinct reviewer seat.
    Accept {
        #[arg(long)]
        issue_id: String,
        #[arg(long)]
        expected_version: u64,
        #[arg(long)]
        reviewer_team: String,
    },
}

#[derive(Subcommand)]
enum DurableAction {
    /// Create or inspect a durable task.
    Create {
        #[arg(long)]
        task_id: String,
        #[arg(long)]
        owner_team: String,
        #[arg(long, default_value_t = 3)]
        restart_limit: u32,
    },
    /// Deliver a typed signal to a durable task.
    Signal {
        #[arg(long)]
        task_id: String,
        #[arg(long)]
        signal_name: String,
        #[arg(long)]
        signal_key: String,
        #[arg(long, default_value = "{}")]
        payload_json: String,
    },
}

enum TransportBackend {
    Remote(String, Option<u64>),
    InProcess(Router, Option<u64>),
}

impl TransportBackend {
    async fn call(
        &self,
        method: &str,
        path_and_query: &str,
        bearer: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Value, TeamLoomError> {
        match self {
            Self::Remote(base_url, epoch) => {
                http_call(base_url, method, path_and_query, bearer, body, *epoch).await
            }
            Self::InProcess(app, epoch) => {
                in_process_call(app, method, path_and_query, bearer, body, *epoch).await
            }
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        let out = json!({
            "ok": false,
            "error": err.to_string(),
            "http_status": err.http_status_code(),
        });
        eprintln!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        std::process::exit(1);
    }
}

async fn run() -> Result<(), TeamLoomError> {
    let cli = Cli::parse();
    let _ = cli.json;
    let bearer = cli.token.clone().or_else(|| cli.operator_token.clone());

    let open_store = || -> Result<TeamLoomStore, TeamLoomError> {
        let store = TeamLoomStore::open(&cli.db, &cli.shared_dir, cli.operator_token.as_deref())?;
        match cli.git_dir.as_deref() {
            Some(dir) => store.with_git_dir(dir),
            None => Ok(store),
        }
    };

    match cli.command {
        Commands::Server {
            bind,
            allow_insecure_lan,
            allow_unauthenticated_lan_board,
            board_bind,
            board_host,
            require_existing,
            require_operator_epoch,
            require_review_session,
            wake_config,
            repository_token,
        } => {
            if cli.url.is_some() {
                return Err(TeamLoomError::InvalidInput(
                    "`teamloom server` cannot run with `--url` client mode".to_string(),
                ));
            }
            if !bind.ip().is_loopback() && !allow_insecure_lan {
                return Err(TeamLoomError::InvalidInput(format!(
                    "refusing to bind non-loopback address '{bind}' without encrypted transport or --allow-insecure-lan (rule O4)"
                )));
            }
            if require_existing && !cli.db.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                return Err(TeamLoomError::InvalidInput(
                    "existing ledger required".into(),
                ));
            }
            let mut store = open_store()?
                .require_operator_epoch(require_operator_epoch)
                .require_review_session(require_review_session);
            if let Some(token) = repository_token {
                store = store.with_repository_token(&token)?;
            }
            let store = Arc::new(store);
            let _relay = wake_config
                .map(|path| teamloom_server::start_wake_relay(Arc::clone(&store), &fs::read(path)?))
                .transpose()?;
            if let Some(viewer) = board_bind {
                return teamloom_server::serve_split(bind, viewer, board_host, store).await;
            }
            return teamloom_server::serve_with_board_policy(
                bind,
                store,
                allow_unauthenticated_lan_board,
            )
            .await;
        }
        Commands::Board {
            action: BoardAction::View { viewer_url },
        } => {
            if !viewer_url.strip_prefix("http://").is_some_and(|origin| {
                !origin.is_empty()
                    && origin
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
            }) {
                return Err(TeamLoomError::InvalidInput(
                    "expected an http viewer origin".into(),
                ));
            }
            return print_json(
                &http_call(&viewer_url, "GET", "/api/board/state", None, None, None).await?,
            );
        }
        Commands::WorkflowCheck { path } => {
            let raw = fs::read_to_string(&path)?;
            let policy = WorkflowPolicy::parse(&raw)?;
            return print_json(&policy);
        }
        Commands::Swarm {
            action: SwarmAction::Plan { file, execute },
        } => {
            let plan: teamloom_core::swarm::SwarmPlan = serde_json::from_slice(&fs::read(file)?)
                .map_err(|e| {
                    TeamLoomError::InvalidInput(format!(
                        "invalid swarm plan at {}:{}",
                        e.line(),
                        e.column()
                    ))
                })?;
            if execute {
                let outcomes = plan.execute()?;
                let ok = outcomes.values().all(|o| {
                    matches!(
                        o,
                        teamloom_core::swarm::Outcome::ProcessOk
                            | teamloom_core::swarm::Outcome::Submitted
                    )
                });
                print_json(&json!({"ok":ok,"outcomes":outcomes}))?;
                if !ok {
                    std::process::exit(1)
                }
                return Ok(());
            }
            return print_json(&json!({"execute":false,"launches":plan.preview()?}));
        }
        Commands::Swarm {
            action:
                SwarmAction::LaunchCmd {
                    team,
                    host,
                    client,
                    worktree,
                    session_id,
                    cloud_env,
                    allow_permission_bypass,
                },
        } => {
            let spec = DaemonLaunchSpec {
                team_name: team,
                host_name: host,
                transport: HostTransport::Local,
                multiplexer: MultiplexerKind::Tern,
                client: ClientKind::parse(&client)?,
                worktree_dir: worktree,
                session_id,
                cloud_env,
            };
            let cmd = build_cli_launch_command_with_policy(&spec, allow_permission_bypass)?;
            return print_json(&json!({ "launch_command": cmd }));
        }
        other_cmd => {
            let backend = if let Some(base_url) = cli.url {
                if cli.git_dir.is_some() {
                    return Err(TeamLoomError::InvalidInput(
                        "configure --git-dir on the server, not the remote client".into(),
                    ));
                }
                TransportBackend::Remote(base_url, cli.expected_epoch)
            } else {
                if !cli.db.exists() && cli.operator_token.is_none() {
                    return Err(TeamLoomError::InvalidInput(format!(
                        "TEAMLOOM_URL is unset and local database '{}' does not exist",
                        cli.db.display()
                    )));
                }
                let store = Arc::new(open_store()?);
                TransportBackend::InProcess(
                    teamloom_server::build_router(store),
                    cli.expected_epoch,
                )
            };
            let resp = dispatch_via_service(&backend, bearer.as_deref(), other_cmd).await?;
            print_json(&resp)?;
        }
    }
    Ok(())
}

async fn dispatch_via_service(
    backend: &TransportBackend,
    token: Option<&str>,
    command: Commands,
) -> Result<Value, TeamLoomError> {
    match command {
        Commands::Server { .. } | Commands::WorkflowCheck { .. } => unreachable!(),
        Commands::Status => backend.call("GET", "/api/status", token, None).await,
        Commands::Retro => backend.call("GET", "/api/retro", token, None).await,
        Commands::Events { since, limit } => {
            let path = format!("/api/events?since={since}&limit={limit}");
            backend.call("GET", &path, token, None).await
        }
        Commands::Board { action } => match action {
            BoardAction::View { .. } => unreachable!(),
            BoardAction::Pair => {
                backend
                    .call("POST", "/api/board/pair", None, Some(&json!({})))
                    .await
            }
            BoardAction::Approve { code } => {
                backend
                    .call(
                        "POST",
                        "/api/board/approve",
                        token,
                        Some(&json!({ "code_12hex": code })),
                    )
                    .await
            }
        },
        Commands::Swarm { action } => match action {
            SwarmAction::LaunchCmd { .. } | SwarmAction::Plan { .. } => unreachable!(),
            SwarmAction::List => backend.call("GET", "/api/swarm/seats", token, None).await,
            SwarmAction::Upsert {
                team,
                role,
                host,
                client,
                state,
                session_id,
                pane_id,
                worktree,
                quota_until,
                seat_token,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/swarm/seats",
                        token,
                        Some(&json!({
                            "team_name": team,
                            "role": role,
                            "host": host,
                            "client": client,
                            "state": state,
                            "session_id": session_id,
                            "pane_id": pane_id,
                            "worktree": worktree,
                            "quota_until": quota_until,
                            "seat_token": seat_token,
                        })),
                    )
                    .await
            }
            SwarmAction::Handoff {
                role,
                from,
                to,
                initiator,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/swarm/handoff",
                        token,
                        Some(&json!({
                            "role": role,
                            "initiator_team": initiator,
                            "from_team": from,
                            "to_team": to,
                        })),
                    )
                    .await
            }
        },
        Commands::A2a { action } => match action {
            A2aAction::Send {
                from,
                to,
                to_role,
                kind,
                in_reply_to,
                idempotency_key,
                subject,
                body_file,
                attachments_file,
                wake,
            } => {
                let body_en = fs::read_to_string(&body_file)?;
                let attachments: Vec<AttachmentRef> = match attachments_file {
                    Some(p) => serde_json::from_str(&fs::read_to_string(p)?)
                        .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?,
                    None => Vec::new(),
                };
                let req = SendA2aRequest {
                    from_team: from,
                    to_team: to,
                    to_role_seat: to_role,
                    kind,
                    in_reply_to,
                    idempotency_key,
                    subject,
                    body_en,
                    attachments,
                    ttl_ms: 86_400_000,
                    request_wake: wake,
                };
                let val = serde_json::to_value(req)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                backend
                    .call("POST", "/api/a2a/send", token, Some(&val))
                    .await
            }
            A2aAction::Notice => {
                let value = backend.call("GET","/api/a2a/notice", token,None).await?;
                let seq:Vec<u64> = serde_json::from_value(value).map_err(|_| TeamLoomError::InvalidInput("invalid notice".into()))?;
                Ok(json!(seq))
            }
            A2aAction::Inbox {
                team,
                unread,
                lease_ms,
                limit,
            } => {
                let mut path = format!("/api/a2a/inbox?team={team}&unread={unread}&limit={limit}");
                if let Some(l) = lease_ms {
                    path.push_str(&format!("&lease_ms={l}"));
                }
                backend.call("GET", &path, token, None).await
            }
            A2aAction::Ack { msg_id, team } => {
                backend
                    .call(
                        "POST",
                        "/api/a2a/ack",
                        token,
                        Some(&json!({ "msg_id": msg_id, "actor_team": team })),
                    )
                    .await
            }
        },
        Commands::Workspace { action } => match action {
            WorkspaceAction::CheckCleanable { resource } => {
                backend
                    .call(
                        "POST",
                        "/api/workspace/check-cleanable",
                        token,
                        Some(&json!({"resource": resource})),
                    )
                    .await
            }
            WorkspaceAction::Put { rel_path, file } => {
                let content_utf8 = fs::read_to_string(&file)?;
                backend
                    .call(
                        "POST",
                        "/api/workspace/artifacts",
                        token,
                        Some(&json!({ "rel_path": rel_path, "content_utf8": content_utf8 })),
                    )
                    .await
            }
            WorkspaceAction::Get {
                rel_path,
                expected_sha256,
            } => {
                let mut path = format!("/api/workspace/artifacts?rel_path={rel_path}");
                if let Some(h) = expected_sha256 {
                    path.push_str(&format!("&expected_sha256={h}"));
                }
                backend.call("GET", &path, token, None).await
            }
        },
        Commands::Scrum { action } => match action {
            ScrumAction::List => {
                backend
                    .call("GET", "/api/scrum/circuits", token, None)
                    .await
            }
            ScrumAction::Register {
                pr,
                caller_team,
                owner,
                verifier_team,
                delivery_team,
                head_sha,
                base_sha,
                diff_file,
                max_objections,
            } => {
                let diff_text = diff_file
                    .map(fs::read_to_string)
                    .transpose()?
                    .unwrap_or_default();
                let mut payload = json!({
                    "pr_number": pr,
                    "caller_team": caller_team,
                    "owner_team": owner,
                    "verifier_team": verifier_team,
                    "delivery_team": delivery_team,
                    "head_sha": head_sha,
                    "base_sha": base_sha,
                    "diff_text": diff_text,
                });
                if let Some(m) = max_objections {
                    payload["default_max_objections"] = json!(m);
                }
                backend
                    .call("POST", "/api/scrum/circuits", token, Some(&payload))
                    .await
            }
            ScrumAction::Reconcile {
                repo,
                pr,
                publish,
                permit_id,
            } => reconcile::run(backend, token, &repo, pr, publish, permit_id.as_deref()).await,
            ScrumAction::ObserveTarget { target_tip_sha } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/observe-target",
                        token,
                        Some(&json!({"target_tip_sha":target_tip_sha})),
                    )
                    .await
            }
            ScrumAction::SyncHead {
                pr,
                target_tip_sha,
                head_sha,
                base_sha,
                diff_file,
            } => {
                let diff_text = diff_file
                    .map(fs::read_to_string)
                    .transpose()?
                    .unwrap_or_default();
                backend
                    .call(
                        "POST",
                        "/api/scrum/sync-head",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "new_head_sha": head_sha,
                            "new_base_sha": base_sha,
                            "target_tip_sha": target_tip_sha,
                            "diff_text": diff_text,
                        })),
                    )
                    .await
            }
            ScrumAction::Ci {
                pr,
                head_sha,
                state,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/ci",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "target_head_sha": head_sha,
                            "ci_state": state,
                        })),
                    )
                    .await
            }
            ScrumAction::Review {
                pr,
                delivery,
                verifier: _,
                reviewer,
                session_id,
                patch_hash,
                verdict,
                report,
                report_file,
            } => {
                let digest = match report_file {
                    Some(path) => {
                        let bytes = fs::read(path)?;
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            return Err(TeamLoomError::InvalidInput("empty review report".into()));
                        }
                        Some(teamloom_core::guard::sha256_hex(&bytes))
                    }
                    None => report,
                };
                backend
                    .call(
                        "POST",
                        "/api/scrum/review",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "is_delivery_gate": delivery,
                            "reviewer_team": reviewer,
                            "session_id":session_id,
                            "target_patch_hash": patch_hash,
                            "verdict": verdict,
                            "report": digest,
                        })),
                    )
                    .await
            }
            ScrumAction::JudgeGrant {
                pr,
                caller_team,
                rationale,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/judge-grant",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "caller_team": caller_team,
                            "rationale_en": rationale,
                        })),
                    )
                    .await
            }
            ScrumAction::JudgeAcceptResiduals {
                pr,
                caller_team,
                patch_hash,
                rationale,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/judge-accept-residuals",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "caller_team": caller_team,
                            "target_patch_hash": patch_hash,
                            "rationale_en": rationale,
                        })),
                    )
                    .await
            }
            ScrumAction::MergeResult{pr,head_sha,permit_id,result}=>backend.call("POST","/api/scrum/merge-result",token,
                Some(&json!({"pr_number":pr,"head_sha":head_sha,"permit_id":permit_id,"result":result}))).await,
            ScrumAction::MergePermit { pr, head_sha, requester_team } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/merge-permit",
                        token,
                        Some(&json!({
                            "head_sha": head_sha,
                            "pr_number": pr,
                            "requester_team": requester_team,
                        })),
                    )
                    .await
            }
            ScrumAction::ObserveMerge {
                pr,
                head_sha,
                merge_sha,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/observe-merge",
                        token,
                        Some(&json!({
                            "pr_number": pr,
                            "merged_head_sha": head_sha,
                            "merge_commit_sha": merge_sha,
                        })),
                    )
                    .await
            }
            ScrumAction::Laws => backend.call("GET", "/api/scrum/laws", token, None).await,
            ScrumAction::RatifyLaw {
                law_id,
                version,
                title,
                body_en,
                header_team,
                pair_team,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/laws",
                        token,
                        Some(&json!({
                            "law_id": law_id,
                            "version": version,
                            "title": title,
                            "body_en": body_en,
                            "header_team": header_team,
                            "pair_team": pair_team,
                        })),
                    )
                    .await
            }
            ScrumAction::Cycle { scope, pm_header } => {
                backend
                    .call(
                        "POST",
                        "/api/scrum/cycle",
                        token,
                        Some(&json!({ "scope": scope, "pm_header": pm_header })),
                    )
                    .await
            }
        },
        Commands::Kanban { action } => match action {
            KanbanAction::List { project } => {
                let mut path = String::from("/api/kanban/sprints");
                if let Some(project) = project {
                    teamloom_core::guard::validate_identifier("project", &project)?;
                    path.push_str("?project=");
                    path.push_str(&project);
                }
                backend.call("GET", &path, token, None).await
            }
            KanbanAction::Project {
                project,
                scopes,
                freeze,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/kanban/project",
                        token,
                        Some(&json!({ "project": project, "scopes": scopes, "freeze": freeze })),
                    )
                    .await
            }
            KanbanAction::UpsertCard {
                scope,
                card_id,
                title,
                state,
                owner,
                pr,
                points,
                summary,
                evidence,
                blocker,
                pinned_resources,
                expected_version,
                actor,
            } => {
                let card = KanbanCard {
                    card_id,
                    title: title.unwrap_or_default(),
                    state: parse_kanban_state(&state)?,
                    owner_team: owner,
                    pr_number: pr,
                    points,
                    result_summary: summary,
                    evidence_ref: evidence,
                    pinned_resources,
                    blocker,
                    done_at_ms: None,
                };
                backend
                    .call(
                        "POST",
                        "/api/kanban/apply",
                        token,
                        Some(&json!({
                            "scope": scope,
                            "expected_version": expected_version,
                            "cards": [card],
                            "actor": actor,
                        })),
                    )
                    .await
            }
            KanbanAction::ApplyBatch {
                scope,
                cards_file,
                expected_version,
                actor,
            } => {
                let cards: Vec<KanbanCard> =
                    serde_json::from_str(&fs::read_to_string(&cards_file)?)
                        .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                backend
                    .call(
                        "POST",
                        "/api/kanban/apply",
                        token,
                        Some(&json!({
                            "scope": scope,
                            "expected_version": expected_version,
                            "cards": cards,
                            "actor": actor,
                        })),
                    )
                    .await
            }
        },
        Commands::Symphony { action } => match action {
            SymphonyAction::Pools => {
                backend
                    .call("GET", "/api/symphony/pools", token, None)
                    .await
            }
            SymphonyAction::Next => backend.call("GET", "/api/symphony/next", token, None).await,
            SymphonyAction::EvoTrend => {
                backend
                    .call("GET", "/api/symphony/evo-trend", token, None)
                    .await
            }
            SymphonyAction::UpsertPool { file } => {
                let v: Value = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                backend
                    .call("POST", "/api/symphony/pools", token, Some(&v))
                    .await
            }
            SymphonyAction::UpsertIssue { file } => {
                let v: Value = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                backend
                    .call("POST", "/api/symphony/issues", token, Some(&v))
                    .await
            }
            SymphonyAction::EditIssue {
                issue_id,
                expected_version,
                linked_pr,
                weight_points,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/symphony/edit-issue",
                        token,
                        Some(&json!({
                            "issue_id": issue_id,
                            "expected_version": expected_version,
                            "linked_pr": linked_pr,
                            "weight_points": weight_points,
                        })),
                    )
                    .await
            }
            SymphonyAction::Claim {
                issue_id,
                holder_team,
                lease_ms,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/symphony/claim",
                        token,
                        Some(&json!({
                            "issue_id": issue_id,
                            "holder_team": holder_team,
                            "lease_ms": lease_ms,
                        })),
                    )
                    .await
            }
            SymphonyAction::CompletePhase {
                issue_id,
                expected_version,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/symphony/complete-phase",
                        token,
                        Some(&json!({
                            "issue_id": issue_id,
                            "expected_version": expected_version,
                        })),
                    )
                    .await
            }
            SymphonyAction::Accept {
                issue_id,
                expected_version,
                reviewer_team,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/symphony/accept",
                        token,
                        Some(&json!({
                            "issue_id": issue_id,
                            "expected_version": expected_version,
                            "reviewer_team": reviewer_team,
                        })),
                    )
                    .await
            }
        },
        Commands::Durable { action } => match action {
            DurableAction::Create {
                task_id,
                owner_team,
                restart_limit,
            } => {
                backend
                    .call(
                        "POST",
                        "/api/durable/tasks",
                        token,
                        Some(&json!({
                            "task_id": task_id,
                            "owner_team": owner_team,
                            "restart_limit": restart_limit,
                        })),
                    )
                    .await
            }
            DurableAction::Signal {
                task_id,
                signal_name,
                signal_key,
                payload_json,
            } => {
                let payload: Value = serde_json::from_str(&payload_json)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                backend
                    .call(
                        "POST",
                        "/api/durable/signal",
                        token,
                        Some(&json!({
                            "task_id": task_id,
                            "signal_name": signal_name,
                            "signal_key": signal_key,
                            "payload": payload,
                        })),
                    )
                    .await
            }
        },
        Commands::DynamicTeamwork { plan_file } => {
            let v: Value = serde_json::from_str(&fs::read_to_string(&plan_file)?)
                .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
            backend
                .call("POST", "/api/durable/dynamic-teamwork", token, Some(&v))
                .await
        }
    }
}

async fn in_process_call(
    app: &Router,
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
    expected_epoch: Option<u64>,
) -> Result<Value, TeamLoomError> {
    let m: Method = method
        .parse()
        .map_err(|e: axum::http::method::InvalidMethod| {
            TeamLoomError::InvalidInput(e.to_string())
        })?;
    let mut builder = Request::builder().method(m).uri(path_and_query);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {}", tok.trim()));
    }
    if let Some(epoch) = expected_epoch {
        builder = builder.header(teamloom_server::EXPECTED_EPOCH, epoch);
    }
    let req = if let Some(v) = body {
        let vec = serde_json::to_vec(v).map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(vec))
            .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?
    } else {
        builder
            .body(Body::empty())
            .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?
    };
    let Ok(resp) = app.clone().oneshot(req).await;
    let status_code = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
    let parsed: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    if status_code >= 400 {
        let msg = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("request failed")
            .to_string();
        return Err(match status_code {
            401 => TeamLoomError::Unauthorized(msg),
            403 => TeamLoomError::Forbidden(msg),
            404 => TeamLoomError::NotFound(msg),
            409 => TeamLoomError::Conflict(msg),
            _ => TeamLoomError::InvalidInput(format!("HTTP {status_code}: {msg}")),
        });
    }
    Ok(parsed)
}

async fn http_call(
    base_url: &str,
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
    expected_epoch: Option<u64>,
) -> Result<Value, TeamLoomError> {
    let stripped = base_url
        .trim()
        .trim_end_matches('/')
        .strip_prefix("http://")
        .ok_or_else(|| {
            TeamLoomError::InvalidInput(format!(
                "TEAMLOOM_URL '{base_url}' must start with http://host:port"
            ))
        })?;
    let host_port = stripped.split('/').next().unwrap_or(stripped);
    let connect_addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };

    let body_bytes = match body {
        Some(v) => serde_json::to_vec(v).map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?,
        None => Vec::new(),
    };

    let mut req = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if let Some(tok) = bearer {
        req.push_str(&format!("Authorization: Bearer {}\r\n", tok.trim()));
    }
    if let Some(epoch) = expected_epoch {
        req.push_str(&format!("{}: {epoch}\r\n", teamloom_server::EXPECTED_EPOCH));
    }
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_bytes.len()
        ));
    }
    req.push_str("\r\n");

    let mut stream = TcpStream::connect(&connect_addr).await?;
    stream.write_all(req.as_bytes()).await?;
    if !body_bytes.is_empty() {
        stream.write_all(&body_bytes).await?;
    }
    stream.flush().await?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;

    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(TeamLoomError::InvalidInput(
            "malformed HTTP response from teamloom server".to_string(),
        ));
    };
    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let status_code = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);
    let is_chunked = hdr_str.lines().any(|l| {
        l.to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    });

    let content_len: Option<usize> = hdr_str.lines().find_map(|line| {
        let lower = line.to_ascii_lowercase();
        lower
            .strip_prefix("content-length:")
            .and_then(|v| v.trim().parse::<usize>().ok())
    });

    let payload_slice = &raw[hdr_end + 4..];
    let decoded = if is_chunked {
        decode_chunked(payload_slice)
    } else {
        payload_slice.to_vec()
    };
    if let Some(expected) = content_len {
        if decoded.len() < expected {
            return Err(TeamLoomError::Io(format!(
                "truncated HTTP response: expected {expected} bytes, received {}",
                decoded.len()
            )));
        }
    }

    if !(200..=299).contains(&status_code) {
        let parsed_err: Value = serde_json::from_slice(&decoded).unwrap_or(Value::Null);
        let msg = parsed_err
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("remote HTTP request returned non-2xx status")
            .to_string();
        return Err(match status_code {
            401 => TeamLoomError::Unauthorized(msg),
            403 => TeamLoomError::Forbidden(msg),
            404 => TeamLoomError::NotFound(msg),
            409 => TeamLoomError::Conflict(msg),
            _ => TeamLoomError::InvalidInput(format!("HTTP {status_code}: {msg}")),
        });
    }

    let parsed: Value = serde_json::from_slice(&decoded).map_err(|e| {
        TeamLoomError::InvalidInput(format!("invalid JSON body from teamloom server: {e}"))
    })?;
    Ok(parsed)
}

fn decode_chunked(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let len_hex = String::from_utf8_lossy(&input[..pos]);
        let clean_hex = len_hex.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(clean_hex, 16) else {
            break;
        };
        input = &input[pos + 2..];
        if chunk_len == 0 || input.len() < chunk_len {
            break;
        }
        out.extend_from_slice(&input[..chunk_len]);
        input = &input[chunk_len..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    out
}

fn parse_kanban_state(raw: &str) -> Result<KanbanCardState, TeamLoomError> {
    match raw {
        "backlog" => Ok(KanbanCardState::Backlog),
        "todo" => Ok(KanbanCardState::Todo),
        "active" => Ok(KanbanCardState::Active),
        "review" => Ok(KanbanCardState::Review),
        "blocked" => Ok(KanbanCardState::Blocked),
        "done" => Ok(KanbanCardState::Done),
        "canceled" => Ok(KanbanCardState::Canceled),
        other => Err(TeamLoomError::InvalidInput(format!(
            "unknown kanban card state '{other}'"
        ))),
    }
}

fn print_json<T: serde::Serialize>(val: &T) -> Result<(), TeamLoomError> {
    let s = serde_json::to_string_pretty(val)
        .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
    println!("{s}");
    Ok(())
}
