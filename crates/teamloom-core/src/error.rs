//! Structured error types and HTTP status mappings for `teamloom`.

use teamloom_formal::circuit::CircuitError;
use teamloom_formal::durable::ParkError;
use teamloom_formal::journal::GovernanceError;
use teamloom_formal::kanban_cas::KanbanCasError;
use teamloom_formal::seat_handoff::SeatError;
use teamloom_formal::symphony::SymphonyError;
use teamloom_symphony::WorkflowError;
use thiserror::Error;

/// Unified error type returned across `teamloom` storage, formal guards, runtime, and HTTP APIs.
#[derive(Debug, Error)]
pub enum TeamLoomError {
    /// Malformed user or agent request parameter.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Secret credential pattern, CJK text in autonomous English-only A2A, or control-char injection.
    #[error("security guard rejected payload: {0}")]
    SecretOrInjectionBlocked(String),
    /// Missing or unrecognized Bearer token.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    /// Authenticated seat lacks permission for the requested action or spoofed identity.
    #[error("forbidden: {0}")]
    Forbidden(String),
    /// Requested entity does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Optimistic concurrency, idempotency mismatch, or state conflict.
    #[error("conflict: {0}")]
    Conflict(String),
    /// PR Gate-Loop Circuit Breaker tripped (`LAW-01`); state is committed before returning 409 (`C1`).
    #[error(
        "PR #{pr_number} tripped gate-loop circuit breaker ({objection_count}/{max_objections} review objections); escalate to pm-pair Judge or abandon"
    )]
    TrippedGateLoop {
        /// Pull request number.
        pr_number: u32,
        /// Committed review-round objection count.
        objection_count: u32,
        /// Configured objection ceiling.
        max_objections: u32,
    },
    /// Formal PR circuit transition violation.
    #[error("circuit rule violation: {0:?}")]
    CircuitViolation(CircuitError),
    /// Formal PM seat exclusivity, fencing epoch, or handoff violation.
    #[error("seat governance violation: {0:?}")]
    SeatViolation(SeatError),
    /// Formal Symphony pool, lease, or phase violation.
    #[error("symphony policy violation: {0:?}")]
    SymphonyViolation(SymphonyError),
    /// Formal Scrum Kanban compare-and-set violation.
    #[error("kanban CAS violation: {0:?}")]
    KanbanViolation(KanbanCasError),
    /// Formal law ratification or terminal teamwork run violation.
    #[error("governance violation: {0:?}")]
    GovernanceViolation(GovernanceError),
    /// Formal durable task park violation.
    #[error("durable park violation: {0:?}")]
    ParkViolation(ParkError),
    /// `WORKFLOW.md` policy parsing error.
    #[error("workflow error: {0}")]
    Workflow(#[from] WorkflowError),
    /// SQLite persistence error.
    #[error("storage error: {0}")]
    Storage(String),
    /// Filesystem or subprocess I/O error.
    #[error("io error: {0}")]
    Io(String),
}

impl TeamLoomError {
    /// Map this error to a canonical HTTP status code (`400`, `401`, `403`, `404`, `409`, `422`, `500`).
    pub fn http_status_code(&self) -> u16 {
        match self {
            Self::InvalidInput(_) | Self::Workflow(_) => 400,
            Self::Unauthorized(_) | Self::SeatViolation(SeatError::UnauthenticatedSeat) => 401,
            Self::Forbidden(_)
            | Self::SeatViolation(
                SeatError::SeatIdentitySpoof | SeatError::UnauthorizedHandoffInitiator,
            )
            | Self::CircuitViolation(
                CircuitError::UnauthorizedMaxObjectionsRaise
                | CircuitError::UnauthorizedJudgeAction
                | CircuitError::UnauthorizedMergeRequester
                | CircuitError::UnauthorizedAbandon
                | CircuitError::Law04ActorCollision,
            )
            | Self::GovernanceViolation(
                GovernanceError::MissingPmHeaderRatifier
                | GovernanceError::MissingPmPairRatifier
                | GovernanceError::SameTeamBilateralCollision,
            ) => 403,
            Self::NotFound(_) => 404,
            Self::SecretOrInjectionBlocked(_) => 422,
            Self::Conflict(_)
            | Self::TrippedGateLoop { .. }
            | Self::CircuitViolation(_)
            | Self::SeatViolation(_)
            | Self::SymphonyViolation(_)
            | Self::KanbanViolation(_)
            | Self::GovernanceViolation(_)
            | Self::ParkViolation(_) => 409,
            Self::Storage(_) | Self::Io(_) => 500,
        }
    }
}

impl From<rusqlite::Error> for TeamLoomError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<std::io::Error> for TeamLoomError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
