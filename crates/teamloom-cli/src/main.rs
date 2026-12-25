//! `teamloom` command-line interface for PM governance, Multi-Host Swarm orchestration,
//! Duplex A2A messaging, Symphony pools, Durable tasks, and Scrum Kanban management.
//!
//! Supports both local SQLite WAL mode (`--db`) and multi-host remote HTTP client mode
//! (`--url http://host:port` + `--token <bearer>`), allowing heterogeneous AI Engineer seats
//! across hosts to share one live `teamloom server`.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use teamloom_core::runtime::{
    build_cli_launch_command_with_policy, ClientKind, DaemonLaunchSpec, HostTransport,
    MultiplexerKind,
};
use teamloom_core::sdk::{dynamic_teamwork, pm_scrum, DynamicTeamworkPlan};
use teamloom_core::store::{now_epoch_ms, AttachmentRef, SendA2aRequest, TeamLoomStore};
use teamloom_core::TeamLoomError;
use teamloom_formal::durable::WaitPolicy;
use teamloom_formal::kanban_cas::KanbanCardState;
use teamloom_symphony::{KanbanCard, SymphonyPoolSpec, SymphonyWorkItem, WorkflowPolicy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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
    /// Per-seat or operator Bearer token for `--url` HTTP client mode.
    #[arg(long, env = "TEAMLOOM_TOKEN")]
    token: Option<String>,
    /// Path to SQLite WAL state database (used by `server` or local direct mode when `--url` is unset).
    #[arg(long, default_value = ".teamloom/state.sqlite", env = "TEAMLOOM_DB")]
    db: PathBuf,
    /// Path to confined shared cross-host artifact workspace.
    #[arg(long, default_value = ".teamloom/shared", env = "TEAMLOOM_SHARED_DIR")]
    shared_dir: PathBuf,
    /// Operator Bearer token used to bootstrap `server` or local direct mode.
    #[arg(long, env = "TEAMLOOM_OPERATOR_TOKEN")]
    operator_token: Option<String>,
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
    },
    /// Inspect complete multi-host swarm, Kanban, Symphony, A2A, laws, and PR circuit telemetry.
    Status,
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
    /// Generate a fresh 12-hex pairing code.
    Pair,
    /// Approve a 12-hex pairing code and print the read-only browser session token.
    Approve { code: String },
}

#[derive(Subcommand)]
enum SwarmAction {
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
        #[arg(long, default_value = "active")]
        state: String,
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
        #[arg(long, default_value_t = false)]
        allow_permission_bypass: bool,
    },
}

#[derive(Subcommand)]
enum A2aAction {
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
        /// Optional JSON file containing `Vec<AttachmentRef>` to bind to this envelope.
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
    /// Register a pull request circuit.
    Register {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        caller_team: Option<String>,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        base_sha: String,
        #[arg(long)]
        diff_file: Option<PathBuf>,
        #[arg(long)]
        max_objections: Option<u32>,
    },
    /// Synchronize observed PR head, base, and diff (operator / repo-sync).
    SyncHead {
        #[arg(long)]
        pr: u32,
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
        #[arg(long)]
        reviewer: String,
        #[arg(long)]
        patch_hash: String,
        #[arg(long)]
        verdict: String,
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
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        requester_team: Option<String>,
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
    /// List all compare-and-set Scrum Kanban sprints.
    List,
    /// Upsert a single Kanban card in a sprint board.
    UpsertCard {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        card_id: String,
        #[arg(long)]
        title: String,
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
    /// Upsert a Symphony capacity pool from JSON (operator).
    UpsertPool {
        #[arg(long)]
        file: PathBuf,
    },
    /// Upsert a Symphony work item from JSON (operator).
    UpsertIssue {
        #[arg(long)]
        file: PathBuf,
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
    let bearer = cli.token.clone().or_else(|| cli.operator_token.clone());

    if let Some(base_url) = cli.url.as_deref() {
        return run_remote(base_url, bearer.as_deref(), cli.command).await;
    }

    let store = Arc::new(TeamLoomStore::open(
        &cli.db,
        &cli.shared_dir,
        cli.operator_token.as_deref(),
    )?);
    let now = now_epoch_ms();

    match cli.command {
        Commands::Server { bind } => {
            teamloom_server::serve(bind, store).await?;
        }
        Commands::Status => {
            print_json(&store.status_snapshot(now)?)?;
        }
        Commands::Events { since, limit } => {
            print_json(&store.list_audit_events(since, limit)?)?;
        }
        Commands::Board { action } => match action {
            BoardAction::Pair => {
                let code = store.create_board_pairing_code(now)?;
                print_json(&json!({
                    "code_12hex": code,
                    "approve_command": format!("teamloom board approve {code}"),
                }))?;
            }
            BoardAction::Approve { code } => {
                let tok = store.approve_board_pairing_code(&code, now)?;
                print_json(&json!({ "ok": true, "board_session_token": tok }))?;
            }
        },
        Commands::Swarm { action } => match action {
            SwarmAction::List => {
                print_json(&store.list_seats(now)?)?;
            }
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
                let rec = store.upsert_seat(
                    &team,
                    &role,
                    &host,
                    &client,
                    session_id.as_deref(),
                    pane_id.as_deref(),
                    worktree.as_deref(),
                    &state,
                    quota_until.as_deref(),
                    None,
                    seat_token.as_deref(),
                    now,
                )?;
                print_json(&rec)?;
            }
            SwarmAction::Handoff {
                role,
                from,
                to,
                initiator,
            } => {
                let is_header = role == "pm-header";
                let is_op = initiator.is_none();
                let ep = store.handoff_pm_role(
                    is_header,
                    initiator.as_deref(),
                    is_op,
                    &from,
                    &to,
                    now,
                )?;
                print_json(&json!({ "ok": true, "new_leader_epoch": ep }))?;
            }
            SwarmAction::LaunchCmd {
                team,
                host,
                client,
                worktree,
                session_id,
                allow_permission_bypass,
            } => {
                let spec = DaemonLaunchSpec {
                    team_name: team,
                    host_name: host,
                    transport: HostTransport::Local,
                    multiplexer: MultiplexerKind::Tern,
                    client: ClientKind::parse(&client)?,
                    worktree_dir: worktree,
                    session_id,
                    cloud_env: None,
                };
                let cmd = build_cli_launch_command_with_policy(&spec, allow_permission_bypass)?;
                print_json(&json!({ "launch_command": cmd }))?;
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
                let rec = store.send_a2a(
                    SendA2aRequest {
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
                    },
                    now,
                )?;
                print_json(&rec)?;
            }
            A2aAction::Inbox {
                team,
                unread,
                lease_ms,
                limit,
            } => {
                let msgs = store.pull_inbox(&team, unread, lease_ms, limit, now)?;
                print_json(&msgs)?;
            }
            A2aAction::Ack { msg_id, team } => {
                let rec = store.ack_a2a(&msg_id, &team, now)?;
                print_json(&rec)?;
            }
        },
        Commands::Workspace { action } => match action {
            WorkspaceAction::Put { rel_path, file } => {
                let bytes = fs::read(&file)?;
                print_json(&store.put_shared_artifact(&rel_path, &bytes)?)?;
            }
            WorkspaceAction::Get {
                rel_path,
                expected_sha256,
            } => {
                let bytes = store.get_shared_artifact(&rel_path, expected_sha256.as_deref())?;
                print_json(&json!({
                    "rel_path": rel_path,
                    "content_utf8": String::from_utf8_lossy(&bytes),
                }))?;
            }
        },
        Commands::Scrum { action } => match action {
            ScrumAction::List => {
                print_json(&store.list_pr_circuits()?)?;
            }
            ScrumAction::Register {
                pr,
                caller_team,
                owner,
                head_sha,
                base_sha,
                diff_file,
                max_objections,
            } => {
                let diff = match diff_file {
                    Some(p) => fs::read(p)?,
                    None => head_sha.as_bytes().to_vec(),
                };
                let is_op = caller_team.is_none();
                let rec = store.register_pr_circuit(
                    pr,
                    caller_team.as_deref(),
                    is_op,
                    &owner,
                    &head_sha,
                    &base_sha,
                    &diff,
                    0,
                    max_objections.unwrap_or(2),
                    None,
                    2,
                    now,
                )?;
                print_json(&rec)?;
            }
            ScrumAction::SyncHead {
                pr,
                head_sha,
                base_sha,
                diff_file,
            } => {
                let diff = match diff_file {
                    Some(p) => fs::read(p)?,
                    None => head_sha.as_bytes().to_vec(),
                };
                print_json(&store.sync_pr_head(pr, &head_sha, &base_sha, &diff, now)?)?;
            }
            ScrumAction::Ci {
                pr,
                head_sha,
                state,
            } => {
                print_json(&store.record_pr_ci(pr, &head_sha, &state, now)?)?;
            }
            ScrumAction::Review {
                pr,
                delivery,
                reviewer,
                patch_hash,
                verdict,
            } => {
                print_json(&store.record_pr_review(
                    pr,
                    delivery,
                    &reviewer,
                    &patch_hash,
                    &verdict,
                    now,
                )?)?;
            }
            ScrumAction::JudgeGrant {
                pr,
                caller_team,
                rationale,
            } => {
                print_json(&store.judge_grant_next_round(
                    pr,
                    Some(&caller_team),
                    false,
                    &rationale,
                    now,
                )?)?;
            }
            ScrumAction::JudgeAcceptResiduals {
                pr,
                caller_team,
                patch_hash,
                rationale,
            } => {
                print_json(&store.judge_accept_residuals(
                    pr,
                    Some(&caller_team),
                    false,
                    &patch_hash,
                    &rationale,
                    now,
                )?)?;
            }
            ScrumAction::MergePermit { pr, requester_team } => {
                let is_op = requester_team.is_none();
                print_json(&store.request_merge_permit(
                    pr,
                    requester_team.as_deref(),
                    is_op,
                    now,
                )?)?;
            }
            ScrumAction::ObserveMerge {
                pr,
                head_sha,
                merge_sha,
            } => {
                print_json(&store.observe_pr_merge(pr, &head_sha, &merge_sha, now)?)?;
            }
            ScrumAction::Laws => {
                print_json(&store.list_laws()?)?;
            }
            ScrumAction::RatifyLaw {
                law_id,
                version,
                title,
                body_en,
                header_team,
                pair_team,
            } => {
                print_json(&store.ratify_law(
                    &law_id,
                    version,
                    &title,
                    &body_en,
                    &header_team,
                    &pair_team,
                    now,
                )?)?;
            }
            ScrumAction::Cycle { scope, pm_header } => {
                print_json(&pm_scrum(&store, &scope, &pm_header, now)?)?;
            }
        },
        Commands::Kanban { action } => match action {
            KanbanAction::List => {
                print_json(&store.list_kanban_sprints()?)?;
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
                expected_version,
                actor,
            } => {
                let card = KanbanCard {
                    card_id,
                    title,
                    state: parse_kanban_state(&state)?,
                    owner_team: owner,
                    pr_number: pr,
                    points,
                    result_summary: summary,
                    evidence_ref: evidence,
                    blocker,
                    done_at_ms: None,
                };
                print_json(&store.apply_kanban_sprint(
                    &scope,
                    expected_version,
                    vec![card],
                    &actor,
                    now,
                )?)?;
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
                print_json(&store.apply_kanban_sprint(
                    &scope,
                    expected_version,
                    cards,
                    &actor,
                    now,
                )?)?;
            }
        },
        Commands::Symphony { action } => match action {
            SymphonyAction::UpsertPool { file } => {
                let pool: SymphonyPoolSpec = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                store.upsert_symphony_pool(&pool)?;
                print_json(&json!({ "ok": true }))?;
            }
            SymphonyAction::UpsertIssue { file } => {
                let item: SymphonyWorkItem = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                store.upsert_symphony_issue(&item, now)?;
                print_json(&json!({ "ok": true }))?;
            }
            SymphonyAction::Claim {
                issue_id,
                holder_team,
                lease_ms,
            } => {
                let ceilings = teamloom_formal::symphony::CapacityCeilings {
                    active_per_pool: 4,
                    active_all: 12,
                    open_trees: 16,
                    final_check_wip: 4,
                    merge_queues: 1,
                    lab_slots: 2,
                };
                let (item, phase) =
                    store.claim_symphony_issue(&issue_id, &holder_team, ceilings, lease_ms, now)?;
                print_json(&json!({ "item": item, "effective_phase": format!("{phase:?}") }))?;
            }
            SymphonyAction::CompletePhase {
                issue_id,
                expected_version,
            } => {
                print_json(&store.complete_symphony_phase(&issue_id, expected_version, 0, now)?)?;
            }
            SymphonyAction::Accept {
                issue_id,
                expected_version,
                reviewer_team,
            } => {
                let (item, pts) = store.accept_symphony_issue(
                    &issue_id,
                    expected_version,
                    &reviewer_team,
                    now,
                )?;
                print_json(&json!({ "item": item, "project_points": pts }))?;
            }
        },
        Commands::Durable { action } => match action {
            DurableAction::Create {
                task_id,
                owner_team,
                restart_limit,
            } => {
                print_json(&store.create_durable_task(
                    &task_id,
                    &owner_team,
                    restart_limit,
                    now,
                )?)?;
            }
            DurableAction::Signal {
                task_id,
                signal_name,
                signal_key,
                payload_json,
            } => {
                let payload: Value = serde_json::from_str(&payload_json)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                let (out, task) = store.deliver_durable_signal(
                    &task_id,
                    &signal_name,
                    &signal_key,
                    &payload,
                    now,
                )?;
                print_json(
                    &json!({ "outcome": format!("{out:?}"), "payload": payload, "task": task }),
                )?;
            }
        },
        Commands::WorkflowCheck { path } => {
            let raw = fs::read_to_string(&path)?;
            let policy = WorkflowPolicy::parse(&raw)?;
            print_json(&policy)?;
        }
        Commands::DynamicTeamwork { plan_file } => {
            let raw = fs::read_to_string(&plan_file)?;
            let plan: DynamicTeamworkPlan = serde_json::from_str(&raw)
                .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
            let (msgs, task) = dynamic_teamwork(&store, &plan, now)?;
            print_json(&json!({
                "dispatched_msg_ids": msgs,
                "parked_task": task,
            }))?;
        }
    }
    Ok(())
}

async fn run_remote(
    base_url: &str,
    token: Option<&str>,
    command: Commands,
) -> Result<(), TeamLoomError> {
    let resp = match command {
        Commands::Server { .. } => {
            return Err(TeamLoomError::InvalidInput(
                "`teamloom server` cannot run with `--url` client mode".to_string(),
            ));
        }
        Commands::Status => http_call(base_url, "GET", "/api/status", token, None).await?,
        Commands::Events { since, limit } => {
            let path = format!("/api/events?since={since}&limit={limit}");
            http_call(base_url, "GET", &path, token, None).await?
        }
        Commands::Board { action } => match action {
            BoardAction::Pair => {
                http_call(base_url, "POST", "/api/board/pair", None, Some(&json!({}))).await?
            }
            BoardAction::Approve { code } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/board/approve",
                    token,
                    Some(&json!({ "code_12hex": code })),
                )
                .await?
            }
        },
        Commands::Swarm { action } => match action {
            SwarmAction::List => {
                http_call(base_url, "GET", "/api/swarm/seats", token, None).await?
            }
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
                http_call(
                    base_url,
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
                .await?
            }
            SwarmAction::Handoff {
                role,
                from,
                to,
                initiator,
            } => {
                http_call(
                    base_url,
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
                .await?
            }
            SwarmAction::LaunchCmd {
                team,
                host,
                client,
                worktree,
                session_id,
                allow_permission_bypass,
            } => {
                let spec = DaemonLaunchSpec {
                    team_name: team,
                    host_name: host,
                    transport: HostTransport::Local,
                    multiplexer: MultiplexerKind::Tern,
                    client: ClientKind::parse(&client)?,
                    worktree_dir: worktree,
                    session_id,
                    cloud_env: None,
                };
                let cmd = build_cli_launch_command_with_policy(&spec, allow_permission_bypass)?;
                json!({ "launch_command": cmd })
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
                http_call(base_url, "POST", "/api/a2a/send", token, Some(&val)).await?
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
                http_call(base_url, "GET", &path, token, None).await?
            }
            A2aAction::Ack { msg_id, team } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/a2a/ack",
                    token,
                    Some(&json!({ "msg_id": msg_id, "actor_team": team })),
                )
                .await?
            }
        },
        Commands::Workspace { action } => match action {
            WorkspaceAction::Put { rel_path, file } => {
                let content_utf8 = fs::read_to_string(&file)?;
                http_call(
                    base_url,
                    "POST",
                    "/api/workspace/artifacts",
                    token,
                    Some(&json!({ "rel_path": rel_path, "content_utf8": content_utf8 })),
                )
                .await?
            }
            WorkspaceAction::Get {
                rel_path,
                expected_sha256,
            } => {
                let mut path = format!("/api/workspace/artifacts?rel_path={rel_path}");
                if let Some(h) = expected_sha256 {
                    path.push_str(&format!("&expected_sha256={h}"));
                }
                http_call(base_url, "GET", &path, token, None).await?
            }
        },
        Commands::Scrum { action } => match action {
            ScrumAction::List => {
                http_call(base_url, "GET", "/api/scrum/circuits", token, None).await?
            }
            ScrumAction::Register {
                pr,
                caller_team,
                owner,
                head_sha,
                base_sha,
                diff_file,
                max_objections,
            } => {
                let diff_text = match diff_file {
                    Some(p) => fs::read_to_string(p)?,
                    None => head_sha.clone(),
                };
                let mut payload = json!({
                    "pr_number": pr,
                    "caller_team": caller_team,
                    "owner_team": owner,
                    "head_sha": head_sha,
                    "base_sha": base_sha,
                    "diff_text": diff_text,
                });
                if let Some(m) = max_objections {
                    payload["default_max_objections"] = json!(m);
                }
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/circuits",
                    token,
                    Some(&payload),
                )
                .await?
            }
            ScrumAction::SyncHead {
                pr,
                head_sha,
                base_sha,
                diff_file,
            } => {
                let diff_text = match diff_file {
                    Some(p) => fs::read_to_string(p)?,
                    None => head_sha.clone(),
                };
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/sync-head",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "new_head_sha": head_sha,
                        "new_base_sha": base_sha,
                        "diff_text": diff_text,
                    })),
                )
                .await?
            }
            ScrumAction::Ci {
                pr,
                head_sha,
                state,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/ci",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "target_head_sha": head_sha,
                        "ci_state": state,
                    })),
                )
                .await?
            }
            ScrumAction::Review {
                pr,
                delivery,
                reviewer,
                patch_hash,
                verdict,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/review",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "is_delivery_gate": delivery,
                        "reviewer_team": reviewer,
                        "target_patch_hash": patch_hash,
                        "verdict": verdict,
                    })),
                )
                .await?
            }
            ScrumAction::JudgeGrant {
                pr,
                caller_team,
                rationale,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/judge-grant",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "caller_team": caller_team,
                        "rationale_en": rationale,
                    })),
                )
                .await?
            }
            ScrumAction::JudgeAcceptResiduals {
                pr,
                caller_team,
                patch_hash,
                rationale,
            } => {
                http_call(
                    base_url,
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
                .await?
            }
            ScrumAction::MergePermit { pr, requester_team } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/merge-permit",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "requester_team": requester_team,
                    })),
                )
                .await?
            }
            ScrumAction::ObserveMerge {
                pr,
                head_sha,
                merge_sha,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/observe-merge",
                    token,
                    Some(&json!({
                        "pr_number": pr,
                        "merged_head_sha": head_sha,
                        "merge_commit_sha": merge_sha,
                    })),
                )
                .await?
            }
            ScrumAction::Laws => http_call(base_url, "GET", "/api/scrum/laws", token, None).await?,
            ScrumAction::RatifyLaw {
                law_id,
                version,
                title,
                body_en,
                header_team,
                pair_team,
            } => {
                http_call(
                    base_url,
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
                .await?
            }
            ScrumAction::Cycle { scope, pm_header } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/scrum/cycle",
                    token,
                    Some(&json!({ "scope": scope, "pm_header": pm_header })),
                )
                .await?
            }
        },
        Commands::Kanban { action } => match action {
            KanbanAction::List => {
                http_call(base_url, "GET", "/api/kanban/sprints", token, None).await?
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
                expected_version,
                actor,
            } => {
                let card = KanbanCard {
                    card_id,
                    title,
                    state: parse_kanban_state(&state)?,
                    owner_team: owner,
                    pr_number: pr,
                    points,
                    result_summary: summary,
                    evidence_ref: evidence,
                    blocker,
                    done_at_ms: None,
                };
                http_call(
                    base_url,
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
                .await?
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
                http_call(
                    base_url,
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
                .await?
            }
        },
        Commands::Symphony { action } => match action {
            SymphonyAction::UpsertPool { file } => {
                let v: Value = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                http_call(base_url, "POST", "/api/symphony/pools", token, Some(&v)).await?
            }
            SymphonyAction::UpsertIssue { file } => {
                let v: Value = serde_json::from_str(&fs::read_to_string(&file)?)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                http_call(base_url, "POST", "/api/symphony/issues", token, Some(&v)).await?
            }
            SymphonyAction::Claim {
                issue_id,
                holder_team,
                lease_ms,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/symphony/claim",
                    token,
                    Some(&json!({
                        "issue_id": issue_id,
                        "holder_team": holder_team,
                        "lease_ms": lease_ms,
                    })),
                )
                .await?
            }
            SymphonyAction::CompletePhase {
                issue_id,
                expected_version,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/symphony/complete-phase",
                    token,
                    Some(&json!({
                        "issue_id": issue_id,
                        "expected_version": expected_version,
                    })),
                )
                .await?
            }
            SymphonyAction::Accept {
                issue_id,
                expected_version,
                reviewer_team,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/symphony/accept",
                    token,
                    Some(&json!({
                        "issue_id": issue_id,
                        "expected_version": expected_version,
                        "reviewer_team": reviewer_team,
                    })),
                )
                .await?
            }
        },
        Commands::Durable { action } => match action {
            DurableAction::Create {
                task_id,
                owner_team,
                restart_limit,
            } => {
                http_call(
                    base_url,
                    "POST",
                    "/api/durable/tasks",
                    token,
                    Some(&json!({
                        "task_id": task_id,
                        "owner_team": owner_team,
                        "restart_limit": restart_limit,
                    })),
                )
                .await?
            }
            DurableAction::Signal {
                task_id,
                signal_name,
                signal_key,
                payload_json,
            } => {
                let payload: Value = serde_json::from_str(&payload_json)
                    .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
                http_call(
                    base_url,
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
                .await?
            }
        },
        Commands::WorkflowCheck { path } => {
            let raw = fs::read_to_string(&path)?;
            let policy = WorkflowPolicy::parse(&raw)?;
            serde_json::to_value(policy).map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?
        }
        Commands::DynamicTeamwork { plan_file } => {
            let v: Value = serde_json::from_str(&fs::read_to_string(&plan_file)?)
                .map_err(|e| TeamLoomError::InvalidInput(e.to_string()))?;
            http_call(
                base_url,
                "POST",
                "/api/durable/dynamic-teamwork",
                token,
                Some(&v),
            )
            .await?
        }
    };
    print_json(&resp)?;
    let _ = WaitPolicy::Any;
    Ok(())
}

async fn http_call(
    base_url: &str,
    method: &str,
    path_and_query: &str,
    bearer: Option<&str>,
    body: Option<&Value>,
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

    let payload_slice = &raw[hdr_end + 4..];
    let decoded = if is_chunked {
        decode_chunked(payload_slice)
    } else {
        payload_slice.to_vec()
    };

    let parsed: Value = serde_json::from_slice(&decoded)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&decoded).to_string() }));

    if status_code >= 400 {
        let msg = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("remote HTTP request failed")
            .to_string();
        return Err(match status_code {
            401 => TeamLoomError::Unauthorized(msg),
            403 => TeamLoomError::Forbidden(msg),
            404 => TeamLoomError::NotFound(msg),
            _ => TeamLoomError::InvalidInput(format!("HTTP {status_code}: {msg}")),
        });
    }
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
