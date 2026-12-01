//! Checking what a `repos.json` entry has mothership run for it: `commands`,
//! `after_worktree_remove` and `sandbox_image`.

use anyhow::{Result, bail};
use std::collections::BTreeMap;

/// Refuses a command without a name of letters, digits, `-` and `_` or without a command, a
/// blank `after_worktree_remove`, and a `sandbox_image` that is not an image name.
pub(super) fn check(
    name: &str,
    commands: &BTreeMap<String, String>,
    after_worktree_remove: Option<&str>,
    sandbox_image: Option<&str>,
) -> Result<()> {
    if let Some((bad, _)) = commands.iter().find(|(n, c)| {
        c.trim().is_empty()
            || n.is_empty()
            || !n
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    }) {
        bail!(
            "repo {name:?} command {bad:?} needs a name of letters, digits, - and _ and a command"
        );
    }
    if after_worktree_remove.is_some_and(|c| c.trim().is_empty()) {
        bail!("repo {name:?} after_worktree_remove is blank; remove it or name a command");
    }
    if let Some(image) = sandbox_image.filter(|i| {
        i.is_empty() || i.starts_with('-') || i.chars().any(|c| c.is_whitespace() || c.is_control())
    }) {
        bail!("repo {name:?} sandbox_image {image:?} is not an image name");
    }
    Ok(())
}
