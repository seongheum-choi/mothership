//! The runner, model, fallback model and effort turns run with unless a session says otherwise:
//! `AGENT_RUNNER`, `CLAUDE_MODEL`, `CLAUDE_FALLBACK_MODEL` and `CLAUDE_EFFORT`, re-read whenever
//! `.env` changes.

use super::vars::Vars;
use crate::shared::{EFFORTS, Runner};

#[derive(Clone, Debug, PartialEq)]
pub struct ModelDefaults {
    pub runner: Runner,
    pub model: String,
    pub fallback_model: String,
    /// `None` leaves the effort off, so the runner picks.
    pub effort: Option<String>,
}

impl ModelDefaults {
    pub(super) fn from_vars(vars: &Vars) -> Self {
        let effort = vars.get("CLAUDE_EFFORT").and_then(|effort| {
            if EFFORTS.contains(&effort.as_str()) {
                return Some(effort);
            }
            tracing::warn!(
                "settings: CLAUDE_EFFORT={effort} is not one of {}; leaving the effort to the runner",
                EFFORTS.join(", ")
            );
            None
        });
        Self {
            runner: runner(vars),
            model: vars.get("CLAUDE_MODEL").unwrap_or_else(|| "opus".into()),
            fallback_model: vars
                .get("CLAUDE_FALLBACK_MODEL")
                .unwrap_or_else(|| "sonnet".into()),
            effort,
        }
    }
}

/// `AGENT_RUNNER`; anything but `claude` or `codex` is warned about and runs Claude Code.
fn runner(vars: &Vars) -> Runner {
    let Some(value) = vars.get("AGENT_RUNNER") else {
        return Runner::default();
    };
    value.parse().unwrap_or_else(|e| {
        tracing::warn!("settings: AGENT_RUNNER: {e}; running claude");
        Runner::default()
    })
}
