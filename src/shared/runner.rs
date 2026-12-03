//! The CLI a turn runs on, the effort levels each takes, and what one scope sets of them.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

/// The CLI that runs a turn: `AGENT_RUNNER`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runner {
    #[default]
    Claude,
    Codex,
}

impl Runner {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// The first event of a run, which an agent that never starts does not send.
    pub fn start_event(self) -> &'static str {
        match self {
            Self::Claude => "`system:init` from Claude Code",
            Self::Codex => "`thread.started` from Codex",
        }
    }
}

impl fmt::Display for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Runner {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        [Self::Claude, Self::Codex]
            .into_iter()
            .find(|runner| runner.name() == s)
            .ok_or_else(|| format!("{s:?} is not a runner; use claude or codex"))
    }
}

/// The effort levels `runner` takes: Claude Code's `--effort` (2.1.331) and Codex's
/// `model_reasoning_effort` (`supported_reasoning_levels` of Codex 0.172's models).
pub const fn efforts(runner: Runner) -> &'static [&'static str] {
    match runner {
        Runner::Claude => &["low", "medium", "high", "xhigh", "max"],
        Runner::Codex => &["low", "medium", "high", "xhigh", "max", "ultra"],
    }
}

/// The effort levels a scope may set: every level some runner takes, which is Codex's list.
/// One the turn's runner does not take is left off that turn (see `session::choice`).
pub const EFFORTS: &[&str] = efforts(Runner::Codex);

/// What one scope sets: a mode file, a repository in `repos.json`, or an issue's labels. A
/// `None` field leaves that field to a wider scope, down to the instance defaults.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelFields {
    pub runner: Option<Runner>,
    pub model: Option<String>,
    pub fallback_model: Option<String>,
    /// One of `EFFORTS`, checked where the scope is read so a bad value is named there, and
    /// against the turn's runner when the turn starts.
    pub effort: Option<String>,
}

pub fn check_effort(effort: &str) -> Result<(), String> {
    if EFFORTS.contains(&effort) {
        return Ok(());
    }
    Err(format!(
        "`{effort}` is not an effort level; use one of {}",
        EFFORTS.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runner_names_round_trip() {
        for runner in [Runner::Claude, Runner::Codex] {
            assert_eq!(runner.name().parse(), Ok(runner));
        }
        assert!("gpt".parse::<Runner>().is_err());
    }

    #[test]
    fn codex_takes_every_effort_claude_code_does() {
        let (claude, codex) = (efforts(Runner::Claude), efforts(Runner::Codex));
        assert!(
            claude.iter().all(|e| codex.contains(e)),
            "so EFFORTS is Codex's"
        );
        assert!(codex.contains(&"ultra") && !claude.contains(&"ultra"));
        assert_eq!(check_effort("ultra"), Ok(()));
        assert!(check_effort("minimal").is_err());
    }
}
