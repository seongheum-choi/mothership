//! Checking what a `repos.json` entry has mothership run for it: `commands`,
//! `after_worktree_remove` and `sandbox_image`.

use anyhow::{Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;

/// One `commands` value as written: the shell command, or it with when to use it.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Command {
    Plain(String),
    Described(Described),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Described {
    command: String,
    when: Option<String>,
}

/// The shell commands by name, and when to use those that say so.
pub(super) type Commands = (BTreeMap<String, String>, BTreeMap<String, String>);

/// Refuses a command without a name of letters, digits, `-` and `_`, without a command, or
/// with a blank `when`, and splits the rest into shell commands and their `when`s.
pub(super) fn commands(name: &str, written: BTreeMap<String, Command>) -> Result<Commands> {
    let (mut commands, mut whens) = (BTreeMap::new(), BTreeMap::new());
    for (n, c) in written {
        let (command, when) = match c {
            Command::Plain(command) => (command, None),
            Command::Described(d) => (d.command, d.when),
        };
        if command.trim().is_empty()
            || n.is_empty()
            || !n
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            bail!(
                "repo {name:?} command {n:?} needs a name of letters, digits, - and _ and a command"
            );
        }
        if let Some(when) = when {
            if when.trim().is_empty() {
                bail!("repo {name:?} command {n:?} has a blank `when`; remove it or say when");
            }
            whens.insert(n.clone(), when);
        }
        commands.insert(n, command);
    }
    Ok((commands, whens))
}

/// Refuses a blank `after_worktree_remove` and a `sandbox_image` that is not an image name.
pub(super) fn check(
    name: &str,
    after_worktree_remove: Option<&str>,
    sandbox_image: Option<&str>,
) -> Result<()> {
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
