//! Which review system finished work goes to; `review` gives each one's instructions.

use anyhow::bail;
use serde::Deserialize;
use std::str::FromStr;

/// `REVIEW_BACKEND`, or a `repos.json` entry's `review_backend`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewBackend {
    GitHub,
    Gerrit,
}

impl FromStr for ReviewBackend {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "github" => Ok(Self::GitHub),
            "gerrit" => Ok(Self::Gerrit),
            other => bail!("unknown REVIEW_BACKEND {other:?} (supported: github, gerrit)"),
        }
    }
}
