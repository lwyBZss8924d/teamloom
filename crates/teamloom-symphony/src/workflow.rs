//! `WORKFLOW.md` policy front-matter parser and prompt template renderer.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use teamloom_formal::a2a_guard::{is_safe_shared_rel_path, is_valid_identifier_bytes};
use teamloom_formal::symphony::{CapacityCeilings, ProjectMode};
use thiserror::Error;

/// Errors returned while parsing or rendering a `WORKFLOW.md` specification.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkflowError {
    /// Front-matter block opened with `---` was never closed.
    #[error("unterminated WORKFLOW.md front-matter block")]
    UnterminatedFrontMatter,
    /// Front-matter key/value syntax or JSON block was invalid.
    #[error("invalid WORKFLOW.md front-matter: {0}")]
    InvalidFrontMatter(String),
    /// Issue identifier or relative workspace root violated Verus path/identifier guards.
    #[error("unsafe workspace identifier or path: {0}")]
    UnsafeWorkspacePath(String),
}

/// Declarative Symphony project workflow policy parsed from `WORKFLOW.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowPolicy {
    /// Project identifier.
    pub project: String,
    /// Active operating mode (`Frozen` or `ActiveBuild`).
    pub mode: String,
    /// Relative directory under the workspace root for isolated per-issue worktrees.
    pub worktree_root: String,
    /// Default claim lease duration in milliseconds.
    pub lease_ms: u64,
    /// Maximum concurrent active claims per pool.
    pub active_per_pool: u32,
    /// Maximum concurrent active claims across all pools.
    pub active_all: u32,
    /// Maximum concurrently open worktrees.
    pub open_trees: u32,
    /// Maximum concurrent items in final verification/integration phases.
    pub final_check_wip: u32,
    /// Maximum concurrent merge slots.
    pub merge_queues: u32,
    /// Maximum concurrent lab validation slots.
    pub lab_slots: u32,
    /// Markdown prompt body rendered for worker threads.
    pub prompt_template: String,
}

impl Default for WorkflowPolicy {
    fn default() -> Self {
        Self {
            project: "default-project".to_string(),
            mode: "active_build".to_string(),
            worktree_root: "workspaces".to_string(),
            lease_ms: 1_800_000,
            active_per_pool: 4,
            active_all: 12,
            open_trees: 16,
            final_check_wip: 4,
            merge_queues: 1,
            lab_slots: 2,
            prompt_template: "Complete issue {{ issue_id }} ({{ title }}) in phase {{ phase }} at {{ worktree }}.".to_string(),
        }
    }
}

impl WorkflowPolicy {
    /// Parse a `WORKFLOW.md` document containing optional `---` front-matter and a Markdown body.
    ///
    /// Front-matter supports either JSON object syntax or simple `key: value` lines so it requires
    /// no unsafe YAML anchors or external parser dependencies.
    pub fn parse(raw: &str) -> Result<Self, WorkflowError> {
        let trimmed = raw.trim_start_matches('\u{feff}');
        let mut policy = Self::default();
        let body = if let Some(rest) = trimmed.strip_prefix("---\n") {
            let Some(end_idx) = rest.find("\n---") else {
                return Err(WorkflowError::UnterminatedFrontMatter);
            };
            let fm = rest[..end_idx].trim();
            let after = &rest[end_idx + 4..];
            let body_slice = after.strip_prefix('\n').unwrap_or(after);
            Self::apply_front_matter(&mut policy, fm)?;
            body_slice.trim()
        } else {
            trimmed.trim()
        };

        if !body.is_empty() {
            policy.prompt_template = body.to_string();
        }
        if !is_valid_identifier_bytes(policy.project.as_bytes()) {
            return Err(WorkflowError::UnsafeWorkspacePath(policy.project));
        }
        if !is_safe_shared_rel_path(policy.worktree_root.as_bytes()) {
            return Err(WorkflowError::UnsafeWorkspacePath(policy.worktree_root));
        }
        Ok(policy)
    }

    fn apply_front_matter(&mut self, fm: &str) -> Result<(), WorkflowError> {
        if fm.is_empty() {
            return Ok(());
        }
        if fm.starts_with('{') {
            let val: serde_json::Value = serde_json::from_str(fm)
                .map_err(|e| WorkflowError::InvalidFrontMatter(e.to_string()))?;
            let Some(obj) = val.as_object() else {
                return Err(WorkflowError::InvalidFrontMatter(
                    "front-matter JSON must be an object".to_string(),
                ));
            };
            for (k, v) in obj {
                let s = match v {
                    serde_json::Value::String(st) => st.clone(),
                    other => other.to_string(),
                };
                self.set_field(k, &s)?;
            }
            return Ok(());
        }
        for raw_line in fm.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else {
                return Err(WorkflowError::InvalidFrontMatter(line.to_string()));
            };
            let clean_val = v.trim().trim_matches('"').trim_matches('\'');
            self.set_field(k.trim(), clean_val)?;
        }
        Ok(())
    }

    fn set_field(&mut self, key: &str, val: &str) -> Result<(), WorkflowError> {
        let parse_u32 = |s: &str| -> Result<u32, WorkflowError> {
            s.parse::<u32>()
                .map_err(|e| WorkflowError::InvalidFrontMatter(format!("{key}: {e}")))
        };
        let parse_u64 = |s: &str| -> Result<u64, WorkflowError> {
            s.parse::<u64>()
                .map_err(|e| WorkflowError::InvalidFrontMatter(format!("{key}: {e}")))
        };
        match key {
            "project" => self.project = val.to_string(),
            "mode" => self.mode = val.to_string(),
            "worktree_root" => self.worktree_root = val.to_string(),
            "lease_ms" => self.lease_ms = parse_u64(val)?,
            "active_per_pool" => self.active_per_pool = parse_u32(val)?,
            "active_all" => self.active_all = parse_u32(val)?,
            "open_trees" => self.open_trees = parse_u32(val)?,
            "final_check_wip" => self.final_check_wip = parse_u32(val)?,
            "merge_queues" => self.merge_queues = parse_u32(val)?,
            "lab_slots" => self.lab_slots = parse_u32(val)?,
            _ => {
                return Err(WorkflowError::InvalidFrontMatter(format!(
                    "unknown WORKFLOW.md key '{key}'"
                )));
            }
        }
        Ok(())
    }

    /// Convert configured mode string to the Verus-verified `ProjectMode` enum.
    pub fn formal_mode(&self) -> ProjectMode {
        if self.mode.eq_ignore_ascii_case("frozen") {
            ProjectMode::Frozen
        } else {
            ProjectMode::ActiveBuild
        }
    }

    /// Convert configured concurrency limits to Verus-verified `CapacityCeilings`.
    pub fn formal_ceilings(&self) -> CapacityCeilings {
        CapacityCeilings {
            active_per_pool: self.active_per_pool,
            active_all: self.active_all,
            open_trees: self.open_trees,
            final_check_wip: self.final_check_wip,
            merge_queues: self.merge_queues,
            lab_slots: self.lab_slots,
        }
    }

    /// Construct a confined per-issue isolated worktree path under `workspace_base`.
    pub fn isolated_worktree_path(
        &self,
        workspace_base: &Path,
        issue_id: &str,
    ) -> Result<PathBuf, WorkflowError> {
        if !is_valid_identifier_bytes(issue_id.as_bytes()) {
            return Err(WorkflowError::UnsafeWorkspacePath(issue_id.to_string()));
        }
        let rel = format!("{}/{}", self.worktree_root, issue_id);
        if !is_safe_shared_rel_path(rel.as_bytes()) {
            return Err(WorkflowError::UnsafeWorkspacePath(rel));
        }
        Ok(workspace_base.join(rel))
    }
}

/// Render `{{ key }}` placeholders inside a `WORKFLOW.md` prompt template.
pub fn render_prompt_template(template: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        let spaced = format!("{{{{ {k} }}}}");
        let tight = format!("{{{{{k}}}}}");
        out = out.replace(&spaced, v).replace(&tight, v);
    }
    out
}
