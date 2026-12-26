//! Resource references are canonical host-local names supplied by a cleaner, never paths resolved
//! by the server. Use the same namespace as the writer (including host prefix, if any).
use std::path::{Component, Path};

use teamloom_formal::resources::blocks_cleanup;

use crate::{guard::detect_secret_pattern, TeamLoomError, TeamLoomStore};

pub(crate) fn validate_pin(value: &str) -> Result<(), TeamLoomError> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > 4096
        || value.chars().any(char::is_control)
        || detect_secret_pattern(value).is_some()
        || Path::new(value)
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(TeamLoomError::InvalidInput(
            "invalid resource reference".into(),
        ));
    }
    Ok(())
}

impl TeamLoomStore {
    /// Reject both descendants and enclosing directories of live pins. This read-only preflight
    /// is a snapshot, not a deletion lease. Keep writers quiescent during any actual cleanup.
    pub fn check_cleanable(&self, resource: &str) -> Result<(), TeamLoomError> {
        validate_pin(resource)?;
        let candidate = Path::new(resource);
        for sprint in self.list_kanban_sprints()? {
            for card in sprint.cards.values() {
                let overlaps = card.pinned_resources.iter().any(|name| {
                    let pin = Path::new(name);
                    pin.starts_with(candidate) || candidate.starts_with(pin)
                });
                if blocks_cleanup(card.state, overlaps) {
                    return Err(TeamLoomError::Conflict(format!(
                        "resource protected by {}/{}",
                        sprint.scope, card.card_id
                    )));
                }
            }
        }
        Ok(())
    }
}
