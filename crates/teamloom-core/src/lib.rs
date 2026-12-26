//! Core storage, security guards, heterogeneous CLI daemon runtime, and durable SDK for `teamloom`.

pub mod error;
pub mod guard;
pub mod resources;
pub mod retro;
pub mod runtime;
pub mod sdk;
pub mod store;

pub use error::TeamLoomError;
pub use runtime::{
    build_cli_launch_command, build_cli_launch_command_with_policy, build_wake_notice, ClientKind,
    DaemonLaunchSpec, HostTransport, MultiplexerKind, RuntimeController,
};
pub use sdk::{durable_step, dynamic_teamwork, pm_scrum, DynamicTeamworkPlan, ScrumCycleReport};
pub use store::TeamLoomStore;
