//! Unified Symphony PM Orchestrator and Compare-And-Set Scrum Kanban engine for `teamloom`.
//!
//! Integrates `WORKFLOW.md` policy loading, isolated per-issue workspace path generation,
//! single-truth PR circuit phase projection (`derive_pr_symphony_phase`), pool capacity and
//! time-budget scheduling, lease-timeout `Uncertain` fencing, and linearizable Scrum Kanban cards.

pub mod engine;
pub mod workflow;

pub use engine::{
    apply_kanban_mutation, compute_effective_phase, evaluate_dispatch, KanbanCard,
    KanbanMutationResult, KanbanSprint, KanbanSprintSummary, SymphonyPoolSpec, SymphonyWorkItem,
};
pub use workflow::{render_prompt_template, WorkflowError, WorkflowPolicy};
