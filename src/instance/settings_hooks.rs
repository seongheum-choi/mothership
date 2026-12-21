//! The hooks of the settings files Claude Code reads for an agent, handed back to it as a
//! plugin: agents run with only plugin hooks allowed (see `crate::agent::claude`), which would
//! otherwise drop the hooks of the user's and the project's settings along with the ones a
//! session could write into a skill, command or agent file.

use crate::config::Config;
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// Writes the plugin holding the hooks of the user's settings and of `workspace`'s project and
/// local settings for session `key`, and returns its directory. A session can write none of
/// those files, nor `<home>/settings-hooks`, where the plugin is kept.
pub fn plugin(cfg: &Config, key: &str, workspace: &Path) -> Result<PathBuf> {
    // Claude Code reads the user's settings from there, and agents inherit mothership's env.
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map_or_else(|| cfg.user_home.join(".claude"), PathBuf::from);
    let sources = [
        user.join("settings.json"),
        workspace.join(".claude/settings.json"),
        workspace.join(".claude/settings.local.json"),
    ];
    let settings: Vec<Value> = sources.iter().filter_map(|p| read(key, p)).collect();
    let dir = cfg
        .home
        .join("settings-hooks")
        .join(crate::store::file_name(key));
    let write = |name: &str, value: Value| -> Result<()> {
        let path = dir.join(name);
        let parent = path.parent().expect("a plugin file is inside the plugin");
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        crate::store::write_private(&path, &serde_json::to_vec(&value)?)
            .with_context(|| format!("writing {}", path.display()))
    };
    write(
        ".claude-plugin/plugin.json",
        json!({ "name": "mothership-settings-hooks" }),
    )?;
    write("hooks/hooks.json", json!({ "hooks": merged(&settings) }))?;
    Ok(dir)
}

/// The settings file at `path`, when there is one Claude Code could read.
fn read(key: &str, path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!("[{key}] {} left out of its hooks: {e}", path.display()))
        .ok()
}

/// Every settings file's `hooks`, each event's matcher groups after those of the files before,
/// as Claude Code merges them across settings levels.
fn merged(settings: &[Value]) -> Map<String, Value> {
    let mut hooks = Map::new();
    let events = settings.iter().filter_map(|s| s["hooks"].as_object());
    for (event, groups) in events.flatten() {
        let Some(groups) = groups.as_array() else {
            continue;
        };
        let all = hooks.entry(event.clone()).or_insert_with(|| json!([]));
        if let Some(all) = all.as_array_mut() {
            all.extend(groups.iter().cloned());
        }
    }
    hooks
}

#[cfg(test)]
mod tests {
    use super::merged;
    use serde_json::{Value, json};

    #[test]
    fn merged_appends_each_events_groups_in_order() {
        let group = |name: &str| json!({ "hooks": [{ "type": "command", "command": name }] });
        let settings = [
            json!({ "hooks": { "Stop": [group("user")], "PreToolUse": [group("user-pre")] } }),
            json!({ "permissions": {} }),
            json!({ "hooks": { "Stop": [group("project")], "Broken": "not a list" } }),
            json!({ "hooks": "not an object" }),
        ];
        assert_eq!(
            Value::Object(merged(&settings)),
            json!({
                "Stop": [group("user"), group("project")],
                "PreToolUse": [group("user-pre")],
            })
        );
        assert!(merged(&[]).is_empty());
    }
}
