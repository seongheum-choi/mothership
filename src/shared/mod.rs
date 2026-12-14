//! What several modules share, kept here so none of them has to import another's adapter for
//! it: value types, `[key=value]` directives, webhook signatures and killing a process tree.
//! Nothing in this module depends on the rest of the crate.

pub mod directive;
pub mod limits;
pub mod process_tree;
mod review;
mod runner;
mod session_rec;
pub mod signature;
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
