//! Raw setting values: the environment over systemd credentials over `<home>/.env`, and the
//! list formats they use.

use anyhow::{Result, anyhow, bail};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

pub(super) struct Vars {
    /// The files systemd passed in `$CREDENTIALS_DIRECTORY`, each named for its key.
    creds: HashMap<String, String>,
    creds_dir: Option<PathBuf>,
    file: HashMap<String, String>,
    file_path: PathBuf,
}

impl Vars {
    pub(super) fn load(home: &Path) -> Self {
        let file_path = home.join(".env");
        let file = parse_env(&std::fs::read_to_string(&file_path).unwrap_or_default());
        let creds_dir = std::env::var_os("CREDENTIALS_DIRECTORY").map(PathBuf::from);
        let creds = creds_dir.as_deref().map_or_default(read_credentials);
        Self {
            creds,
            creds_dir,
            file,
            file_path,
        }
    }

    /// `$CREDENTIALS_DIRECTORY`, which agents must not read.
    pub(super) fn credentials_dir(&self) -> Option<&Path> {
        self.creds_dir.as_deref()
    }

    /// Keys added, removed or changed in `<home>/.env` since `old` read it, sorted, leaving out
    /// `hot` ones and those the process environment or a credential sets, since both win over
    /// the file.
    pub(super) fn changed_since(&self, old: &Self, hot: &[&str]) -> Vec<String> {
        changed_keys(&old.file, &self.file, hot, |key| {
            std::env::var_os(key).is_some() || self.creds.contains_key(key)
        })
    }

    pub(super) fn get(&self, key: &str) -> Option<String> {
        std::env::var(key)
            .ok()
            .or_else(|| self.creds.get(key).cloned())
            .or_else(|| self.file.get(key).cloned())
            .filter(|v| !v.is_empty())
    }

    /// Where a key's value may come from, for messages about a missing one.
    fn sources(&self) -> String {
        match &self.creds_dir {
            Some(dir) => format!(
                "environment, {} or {}",
                dir.display(),
                self.file_path.display()
            ),
            None => format!("environment or {}", self.file_path.display()),
        }
    }

    pub(super) fn require(&self, key: &str) -> Result<String> {
        self.get(key)
            .ok_or_else(|| anyhow!("missing required setting {key} ({})", self.sources()))
    }

    /// The CLI in `key`, `default` when unset (see [`check_cli`]).
    pub(super) fn cli(&self, key: &str, default: &str, user_home: &Path) -> Result<String> {
        check_cli(
            key,
            self.get(key).unwrap_or_else(|| default.into()),
            user_home,
        )
    }

    /// The comma-separated list in `key` (see [`parse_list`]), empty when unset.
    pub(super) fn list(&self, key: &str) -> Vec<String> {
        self.get(key).map_or_default(|l| parse_list(&l))
    }

    /// Pair each key with its value, warning about any key that has none so a missing secret
    /// is visible at startup rather than as a silent agent failure.
    pub(super) fn resolve_keys(&self, keys: &[String]) -> Vec<(String, String)> {
        keys.iter()
            .filter_map(|key| {
                if let Some(value) = self.get(key) {
                    return Some((key.clone(), value));
                }
                tracing::warn!(
                    "AGENT_ENV lists {key}, but it has no value in the {}",
                    self.sources()
                );
                None
            })
            .collect()
    }
}

/// Each file in `dir` as a key and its trimmed contents, as systemd's `LoadCredential=` and
/// `LoadCredentialEncrypted=` lay them out. They are read at every reload, though they change
/// only when the unit restarts.
fn read_credentials(dir: &Path) -> HashMap<String, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!("cannot read CREDENTIALS_DIRECTORY {}: {e}", dir.display());
            return HashMap::new();
        }
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let key = entry.file_name().into_string().ok()?;
            match std::fs::read_to_string(entry.path()) {
                Ok(value) => Some((key, value.trim().to_string())),
                Err(e) => {
                    tracing::warn!("cannot read credential {key}: {e}");
                    None
                }
            }
        })
        .collect()
}

/// Keys added, removed or changed between two readings of `.env`, sorted, leaving out `hot`
/// ones and those `overridden` says the environment sets.
fn changed_keys(
    old: &HashMap<String, String>,
    new: &HashMap<String, String>,
    hot: &[&str],
    overridden: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut keys: Vec<String> = old
        .keys()
        .chain(new.keys())
        .filter(|key| old.get(*key) != new.get(*key))
        .filter(|key| !hot.contains(&key.as_str()) && !overridden(key))
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// A CLI setting is a name looked for on `PATH` or an absolute path, `~/` standing for the
/// user's home. A relative path with a `/` would be found from mothership's directory by the
/// check but from the turn's by the spawn.
fn check_cli(key: &str, value: String, user_home: &Path) -> Result<String> {
    let value = match value.strip_prefix("~/") {
        Some(rest) => user_home.join(rest).display().to_string(),
        None => value,
    };
    if value.contains('/') && !Path::new(&value).is_absolute() {
        bail!("{key} must be a name found on PATH or an absolute path, not {value:?}");
    }
    Ok(value)
}

/// The value of `key` in an environment list: the last one, as a process given the list in
/// order would see it.
pub fn last_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Split a comma-separated list (`AGENT_ENV`, `GITHUB_TRUSTED_LOGINS`): trimmed, empties
/// dropped, first occurrence of each kept.
pub(super) fn parse_list(list: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in list.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        if !keys.iter().any(|seen| seen == key) {
            keys.push(key.to_string());
        }
    }
    keys
}

/// A comma-separated path list (`SANDBOX_READ`, `SANDBOX_WRITE`) with `~` standing for the
/// user's home, since the deny rules need absolute paths. The OS sandbox judges a symlink by
/// its target, so a symlink's resolved target is listed after it, and a path that does not
/// exist yet is resolved through its nearest existing ancestor (`/tmp/x` is `/private/tmp/x`
/// on macOS).
pub(super) fn parse_paths(key: &str, list: Option<&str>, user_home: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for p in parse_list(list.unwrap_or_default()) {
        let path = match p.strip_prefix('~') {
            Some("") => user_home.to_path_buf(),
            Some(rest) if rest.starts_with('/') => user_home.join(&rest[1..]),
            _ => PathBuf::from(&p),
        };
        if path == user_home {
            // The deny rules are per entry of home, so home itself cannot be an exception;
            // listing it would silently deny everything instead.
            bail!("{key} cannot list the home directory itself; name the paths inside it");
        }
        let target = resolve(&path).filter(|t| *t != path);
        paths.push(path);
        paths.extend(target);
    }
    Ok(paths)
}

/// `path` with its nearest existing ancestor's symlinks resolved and the missing rest appended.
fn resolve(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|ancestor| {
        let resolved = std::fs::canonicalize(ancestor).ok()?;
        Some(resolved.join(path.strip_prefix(ancestor).ok()?))
    })
}

/// A comma-separated list of entries directly under the user's home (`SANDBOX_SKIP_DENY`),
/// `~/` allowed. They are not resolved: touching a macOS privacy-protected folder from a
/// background process is what this setting exists to avoid.
pub(super) fn parse_home_entries(
    key: &str,
    list: Option<&str>,
    user_home: &Path,
) -> Result<Vec<PathBuf>> {
    parse_list(list.unwrap_or_default())
        .into_iter()
        .map(|p| {
            let path = match p.strip_prefix("~/") {
                Some(rest) => user_home.join(rest),
                None => PathBuf::from(&p),
            };
            let path: PathBuf = path.components().collect();
            if path.parent() == Some(user_home) && path.file_name().is_some() {
                Ok(path)
            } else {
                bail!(
                    "{key} lists {p}, which is not an entry directly under {}",
                    user_home.display()
                )
            }
        })
        .collect()
}

/// `KEY=value` lines of a `.env` file: blank lines and `#` comments skipped, both sides trimmed,
/// and the value's surrounding double quotes dropped.
fn parse_env(text: &str) -> HashMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Vars, changed_keys, check_cli, last_value, parse_env, parse_home_entries, parse_list,
        parse_paths, read_credentials,
    };
    use std::{
        collections::HashMap,
        path::{Path, PathBuf},
    };

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    /// `PATH` is always in the environment; the other keys are in none.
    #[test]
    fn the_environment_wins_over_credentials_and_credentials_over_dotenv() {
        let dir = std::env::temp_dir().join(format!("mothership-creds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (key, value) in [
            ("PATH", "creds"),
            ("MOTHERSHIP_T_CREDS", "creds\n"),
            ("MOTHERSHIP_T_BOTH", "creds"),
        ] {
            std::fs::write(dir.join(key), value).unwrap();
        }
        let file = env(&[
            ("PATH", "file"),
            ("MOTHERSHIP_T_BOTH", "file"),
            ("MOTHERSHIP_T_FILE", "file"),
        ]);
        let vars = Vars {
            creds: read_credentials(&dir),
            creds_dir: Some(dir.clone()),
            file,
            file_path: PathBuf::from("/nonexistent/.env"),
        };
        assert_eq!(vars.get("PATH"), std::env::var("PATH").ok());
        assert_eq!(
            vars.get("MOTHERSHIP_T_CREDS").as_deref(),
            Some("creds"),
            "a credential alone is a setting, its trailing newline dropped"
        );
        assert_eq!(vars.get("MOTHERSHIP_T_BOTH").as_deref(), Some("creds"));
        assert_eq!(vars.get("MOTHERSHIP_T_FILE").as_deref(), Some("file"));
        let err = vars.require("MOTHERSHIP_T_NONE").unwrap_err().to_string();
        assert!(err.contains(&dir.display().to_string()), "{err}");

        // A `.env` change to a key a credential sets changes nothing.
        let old = Vars {
            creds: vars.creds.clone(),
            creds_dir: None,
            file: env(&[("MOTHERSHIP_T_FILE", "old"), ("MOTHERSHIP_T_BOTH", "old")]),
            file_path: PathBuf::new(),
        };
        assert_eq!(vars.changed_since(&old, &[]), ["MOTHERSHIP_T_FILE"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn changed_keys_lists_added_removed_and_changed_keys() {
        let old = env(&[("BIND", "a"), ("ZULIP_SITE", "z"), ("AGENT_NAME", "m")]);
        let new = env(&[
            ("BIND", "b"),
            ("AGENT_NAME", "m"),
            ("LINEAR_CLIENT_ID", "c"),
        ]);
        assert_eq!(
            changed_keys(&old, &new, &[], |_| false),
            ["BIND", "LINEAR_CLIENT_ID", "ZULIP_SITE"]
        );
    }

    #[test]
    fn changed_keys_leaves_out_hot_and_overridden_keys() {
        let hot = ["REPO_PATH", "BASE_BRANCH", "CLAUDE_EFFORT"];
        let old = env(&[("REPO_PATH", "/a"), ("BIND", "a")]);
        let new = env(&[
            ("REPO_PATH", "/b"),
            ("BASE_BRANCH", "dev"),
            ("CLAUDE_EFFORT", "max"),
            ("BIND", "b"),
        ]);
        assert_eq!(
            changed_keys(&old, &new, &hot, |k| k == "BIND"),
            [] as [String; 0]
        );
        assert_eq!(changed_keys(&old, &old, &hot, |_| false), [] as [String; 0]);
    }

    #[test]
    fn a_cli_is_a_name_or_an_absolute_path() {
        let home = Path::new("/nonexistent/me");
        let cli = |value: &str| check_cli("CLAUDE_BIN", value.into(), home);
        assert_eq!(cli("claude").unwrap(), "claude");
        assert_eq!(cli("/usr/bin/claude").unwrap(), "/usr/bin/claude");
        assert_eq!(
            cli("~/.local/bin/claude").unwrap(),
            "/nonexistent/me/.local/bin/claude"
        );
        for relative in ["bin/claude", "./claude", "../claude", "~other/claude"] {
            let err = cli(relative).unwrap_err();
            assert!(err.to_string().starts_with("CLAUDE_BIN must be"), "{err}");
        }
    }

    #[test]
    fn the_last_value_of_a_key_wins() {
        let env = [("A", "1"), ("B", "2"), ("A", "3")].map(|(k, v)| (k.into(), v.into()));
        assert_eq!(last_value(&env, "A"), Some("3"));
        assert_eq!(last_value(&env, "B"), Some("2"));
        assert_eq!(last_value(&env, "C"), None);
    }

    #[test]
    fn reads_env_lines() {
        let env = parse_env(
            "# comment\n\n  TOKEN = \"a=b\" \nURL=https://x?y=1\nEMPTY=\nnot a setting\n  # KEY=no\n",
        );
        let get = |k: &str| env.get(k).map(String::as_str);
        assert_eq!(
            get("TOKEN"),
            Some("a=b"),
            "quotes and spaces go, `=` in a value stays"
        );
        assert_eq!(get("URL"), Some("https://x?y=1"));
        assert_eq!(
            get("EMPTY"),
            Some(""),
            "kept here; `get` treats it as unset"
        );
        assert_eq!(get("KEY"), None, "commented out");
        assert_eq!(env.len(), 3);
    }

    #[test]
    fn drops_empty_entries() {
        assert_eq!(parse_list(" , A ,, B , "), ["A", "B"]);
    }

    #[test]
    fn deduplicates_keeping_first() {
        assert_eq!(parse_list("A,B,A"), ["A", "B"]);
    }

    #[test]
    fn empty_list_yields_no_keys() {
        let none: [String; 0] = [];
        assert_eq!(parse_list(""), none);
        assert_eq!(parse_list("   "), none);
    }

    #[test]
    fn parse_paths_expands_the_user_home() {
        let home = Path::new("/nonexistent/me");
        assert_eq!(
            parse_paths("K", Some("~/.cargo, /nonexistent/tools,~other/x"), home).unwrap(),
            [
                PathBuf::from("/nonexistent/me/.cargo"),
                PathBuf::from("/nonexistent/tools"),
                PathBuf::from("~other/x"),
            ]
        );
        assert_eq!(parse_paths("K", None, home).unwrap(), [] as [PathBuf; 0]);
    }

    #[test]
    fn parse_paths_refuses_the_home_directory_itself() {
        let home = Path::new("/nonexistent/me");
        let err = parse_paths("SANDBOX_READ", Some("~/.cargo,~"), home).unwrap_err();
        assert!(err.to_string().starts_with("SANDBOX_READ"), "{err}");
        assert!(parse_paths("K", Some("/nonexistent/me"), home).is_err());
    }

    #[test]
    fn parse_paths_adds_symlink_targets() {
        let home = std::env::temp_dir().join(format!("mothership-paths-{}", std::process::id()));
        std::fs::create_dir_all(home.join("settings/git")).unwrap();
        std::fs::write(home.join("settings/git/.gitconfig"), "").unwrap();
        std::os::unix::fs::symlink(
            home.join("settings/git/.gitconfig"),
            home.join(".gitconfig"),
        )
        .unwrap();
        // The temporary directory may itself sit behind a symlink (`/var` on macOS).
        let target = std::fs::canonicalize(home.join("settings/git/.gitconfig")).unwrap();
        let settings = std::fs::canonicalize(home.join("settings")).unwrap();

        let paths = parse_paths("K", Some("~/.gitconfig,~/settings"), &home).unwrap();
        let mut expected = vec![home.join(".gitconfig"), target, home.join("settings")];
        if settings != home.join("settings") {
            expected.push(settings.clone());
        }
        assert_eq!(paths, expected);

        // A path that does not exist yet still gets its resolved spelling.
        std::os::unix::fs::symlink(home.join("settings"), home.join("linked")).unwrap();
        let paths = parse_paths("K", Some("~/linked/later/dir"), &home).unwrap();
        assert_eq!(
            paths,
            [home.join("linked/later/dir"), settings.join("later/dir")]
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn parse_home_entries_takes_only_direct_children_of_home() {
        let home = Path::new("/nonexistent/me");
        assert_eq!(
            parse_home_entries("K", Some("~/Documents, /nonexistent/me/Desktop/"), home).unwrap(),
            [
                PathBuf::from("/nonexistent/me/Documents"),
                PathBuf::from("/nonexistent/me/Desktop"),
            ]
        );
        assert_eq!(
            parse_home_entries("K", None, home).unwrap(),
            [] as [PathBuf; 0]
        );
        for bad in [
            "~/Documents/work",
            "~",
            "~/",
            "/elsewhere/Documents",
            "Documents",
            "~/..",
        ] {
            let err = parse_home_entries("SANDBOX_SKIP_DENY", Some(bad), home).unwrap_err();
            assert!(
                err.to_string().starts_with("SANDBOX_SKIP_DENY"),
                "{bad}: {err}"
            );
        }
    }
}
