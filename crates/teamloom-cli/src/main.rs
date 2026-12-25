//! `teamloom` command-line interface for PM governance, Multi-Host Swarm orchestration,
//! Duplex A2A messaging, Symphony pools, and Scrum Kanban management.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use teamloom_core::runtime::{
    build_cli_launch_command, ClientKind, DaemonLaunchSpec, HostTransport, MultiplexerKind,
};
use teamloom_core::sdk::{dynamic_teamwork, pm_scrum, DynamicTeamworkPlan};
use teamloom_core::store::{now_epoch_ms, SendA2aRequest, TeamLoomStore};
use teamloom_core::TeamLoomError;
use teamloom_formal::kanban_cas::KanbanCardState;
use teamloom_symphony::{KanbanCard, WorkflowPolicy};

#[derive(Parser)]
#[command(
    name = "teamloom",
    version,
    about = "teamloom: a PM control plane for persistent agent teams, with duplex A2A and formally verified delivery rules."
)]
struct Cli {
    /// Path to SQLite WAL state database.
    #[arg(long, default_value = ".teamloom/state.sqlite", env = "TEAMLOOM_DB")]
    db: PathBuf,
    /// Path to confined shared cross-host artifact workspace.
    #[arg(long, default_value = ".teamloom/shared", env = "TEAMLOOM_SHARED_DIR")]
    shared_dir: PathBuf,
    /// Operator Bearer token used to bootstrap or authenticate administrative actions.
    #[arg(long, env = "TEAMLOOM_OPERATOR_TOKEN")]
    operator_token: Option<String>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the authenticated Axum HTTP control plane and `/board` cockpit.
    Server {
        /// Bind `host:port` (defaults to loopback `127.0.0.1:47492`).
        #[arg(long, default_value = "127.0.0.1:47492", env = "TEAMLOOM_BIND")]
        bind: SocketAddr,
    },
    /// Inspect complete multi-host swarm, Kanban, Symphony, A2A, and PR circuit telemetry.
    Status,
    /// Read append-only audit events after `--since`.
    Events {
        #[arg(long, default_value_t = 0)]
        since: u64,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Manage 12-hex one-time browser pairing for the read-only `/board` cockpit.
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
    /// Operate Anti-Trap PR Gate-Loop Circuit Breakers (`LAW-01`, `LAW-02`, `LAW-04`).
    Scrum {
        #[command(subcommand)]
        action: ScrumAction,
    },
    /// Operate compare-and-set Scrum Kanban sprints and cards (`LAW-03`).
    Kanban {
        #[command(subcommand)]
        action: KanbanAction,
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
enum ScrumAction {
    /// List all tracked PR circuits.
    List,
    /// Register a pull request circuit.
    Register {
        #[arg(long)]
        pr: u32,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        head_sha: String,
        #[arg(long)]
        base_sha: String,
        #[arg(long)]
        diff_file: Option<PathBuf>,
        #[arg(long, default_value_t = 2)]
        max_objections: u32,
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
        blocker: Option<String>,
        #[arg(long)]
        expected_version: Option<u64>,
        #[arg(long, default_value = "operator")]
        actor: String,
    },
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        let out = serde_json::json!({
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
                print_json(&serde_json::json!({
                    "code_12hex": code,
                    "approve_command": format!("teamloom board approve {code}"),
                }))?;
            }
            BoardAction::Approve { code } => {
                let tok = store.approve_board_pairing_code(&code, now)?;
                print_json(&serde_json::json!({ "ok": true, "board_session_token": tok }))?;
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
                print_json(&serde_json::json!({ "ok": true, "new_leader_epoch": ep }))?;
            }
            SwarmAction::LaunchCmd {
                team,
                host,
                client,
                worktree,
                session_id,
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
                let cmd = build_cli_launch_command(&spec)?;
                print_json(&serde_json::json!({ "launch_command": cmd }))?;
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
                wake,
            } => {
                let body_en = fs::read_to_string(&body_file)?;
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
                        attachments: Vec::new(),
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
        Commands::Scrum { action } => match action {
            ScrumAction::List => {
                print_json(&store.list_pr_circuits()?)?;
            }
            ScrumAction::Register {
                pr,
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
                let rec = store.register_pr_circuit(
                    pr,
                    None,
                    true,
                    &owner,
                    &head_sha,
                    &base_sha,
                    &diff,
                    0,
                    max_objections,
                    None,
                    2,
                    now,
                )?;
                print_json(&rec)?;
            }
            ScrumAction::Review {
                pr,
                delivery,
                reviewer,
                patch_hash,
                verdict,
            } => {
                let rec =
                    store.record_pr_review(pr, delivery, &reviewer, &patch_hash, &verdict, now)?;
                print_json(&rec)?;
            }
            ScrumAction::Cycle { scope, pm_header } => {
                let rep = pm_scrum(&store, &scope, &pm_header, now)?;
                print_json(&rep)?;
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
                blocker,
                expected_version,
                actor,
            } => {
                let st = parse_kanban_state(&state)?;
                let card = KanbanCard {
                    card_id,
                    title,
                    state: st,
                    owner_team: owner,
                    pr_number: pr,
                    blocker,
                    done_at_ms: None,
                };
                let res =
                    store.apply_kanban_sprint(&scope, expected_version, vec![card], &actor, now)?;
                print_json(&res)?;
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
            print_json(&serde_json::json!({
                "dispatched_msg_ids": msgs,
                "parked_task": task,
            }))?;
        }
    }
    Ok(())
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
