//! Killing a process and everything it started, for agents and host runs alike.

use std::process::Stdio;

/// Kills `root` and everything it started. Agents run shell commands in their own process
/// groups, so the tree is walked by parent: each process is frozen (SIGSTOP) while its children
/// are listed, so it cannot fork past the sweep, and killed right after. One shell does all three,
/// so a process is never left frozen, even when mothership dies in the middle of the sweep.
pub fn kill(root: u32) {
    const FREEZE_LIST_KILL: &str = r#"kill -STOP "$1"; pgrep -P "$1"; kill -KILL "$1""#;
    let mut tree = vec![root.to_string()];
    let mut next = 0;
    while let Some(pid) = tree.get(next).cloned() {
        let out = std::process::Command::new("sh")
            .env_remove("GERRIT_HTTP_PASSWORD")
            .args(["-c", FREEZE_LIST_KILL, "sh", &pid])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = out {
            tree.extend(
                String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .map(String::from),
            );
        }
        next += 1;
    }
}
