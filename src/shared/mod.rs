//! Value types several modules share, kept here so none of them has to import another's
//! adapter for them. Nothing in this module depends on the rest of the crate.

pub mod limits;
mod review;
mod runner;
mod session_rec;
mod tokens;

pub use review::ReviewBackend;
pub use runner::{EFFORTS, ModelFields, Runner, check_effort, efforts};
pub use session_rec::{Launched, PullRequestRef, Replaced, SessionRec};
pub use tokens::{Tokens, UserTokens};

use std::path::PathBuf;

/// The repository a session's worktree was cut from: its main clone and default branch.
#[derive(Debug, Clone)]
pub struct GitRepo {
    pub clone: PathBuf,
    pub base: String,
}
