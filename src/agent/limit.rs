//! Claude account selection and the move to Codex after all accounts hit their limits.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Active resets in configuration order, with one entry for the CLI login when no token is set.
pub struct Limits(pub Vec<Option<u64>>);

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    Claude(usize),
    Codex,
    Pinned,
    Failed,
}

impl Limits {
    pub fn select(&self, tried: &[usize], pinned: bool, codex_available: bool) -> Next {
        if let Some(index) = self.available(tried) {
            Next::Claude(index)
        } else if !pinned && codex_available {
            Next::Codex
        } else if tried.is_empty() {
            // With no fallback, give the primary one chance even during a known limit.
            Next::Claude(0)
        } else if pinned {
            Next::Pinned
        } else {
            Next::Failed
        }
    }

    /// Even a refusal without a reset time must not loop back to the same token.
    fn available(&self, tried: &[usize]) -> Option<usize> {
        (0..self.0.len()).find(|i| self.0[*i].is_none() && !tried.contains(i))
    }

    /// The first reset only applies when every entry has a reset. `None` sorts first.
    pub fn until(&self) -> Option<u64> {
        self.0.iter().copied().min().flatten()
    }

    /// The thought that opens a later turn that runs on Codex while the limit lasts.
    pub fn still_limited(&self) -> String {
        let resets_at = self
            .until()
            .expect("initial Codex fallback requires every account to be limited");
        format!(
            "Claude usage limit until {} → running on Codex",
            utc(resets_at)
        )
    }

    pub fn status(&self) -> Vec<serde_json::Value> {
        self.0
            .iter()
            .enumerate()
            .map(|(i, at)| {
                serde_json::json!({
                    "account": i + 1, "limited_until": at
                })
            })
            .collect()
    }
}

/// Added to the failure of a turn that hit the limit on a session `[runner=claude]` keeps on
/// Claude Code.
pub const PINNED: &str = "This session is pinned to Claude Code with `[runner=claude]`, so it \
     does not move to Codex. Reply with `[runner=default]` or `[runner=codex]` to let it.";

/// Where the CLI `bin` is: a path to an executable file, or a name found on `path`, the `PATH`
/// the agent process gets, so the check sees what the launch will. `None` falls back to this
/// process's `PATH`, which the agent inherits when nothing sets one. Like `execvp`, a file
/// without an execute bit is skipped, so it does not hide a runnable one later on `PATH`.
pub fn locate(bin: &str, path: Option<&str>) -> Option<PathBuf> {
    if bin.contains('/') {
        return executable(Path::new(bin)).then(|| PathBuf::from(bin));
    }
    let path = path
        .map(OsString::from)
        .or_else(|| std::env::var_os("PATH"))?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(bin))
        .find(|file| executable(file))
}

/// A file, through links, that someone may execute.
fn executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The thought that opens a turn moved to Codex as Claude Code hit its limit.
pub fn switched(resets_at: Option<u64>) -> String {
    let until = resets_at.map_or_else(String::new, |t| format!(" until {}", utc(t)));
    format!("Claude usage limit reached → switching to Codex{until}")
}

pub fn running_on_account(index: usize) -> String {
    format!(
        "Claude usage limit → running on Claude account #{}",
        index + 1
    )
}

pub fn switching_account(index: usize) -> String {
    format!(
        "Claude usage limit reached → switching to Claude account #{}",
        index + 1
    )
}

/// Unix seconds as `2026-10-12 14:05 UTC`.
fn utc(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Howard Hinnant's civil_from_days, for days since 1970-01-01 that are not negative.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_untried_accounts_even_when_a_refusal_had_no_reset() {
        let limits = Limits(vec![None, Some(100), None]);
        assert_eq!(limits.select(&[], false, true), Next::Claude(0));
        assert_eq!(limits.select(&[0], true, true), Next::Claude(2));
        assert_eq!(limits.select(&[0, 2], false, true), Next::Codex);
        assert_eq!(limits.select(&[0, 2], false, false), Next::Failed);
    }

    #[test]
    fn all_limited_without_a_fallback_tries_the_primary_only_once() {
        let limits = Limits(vec![Some(200), Some(100)]);
        assert_eq!(limits.select(&[], false, true), Next::Codex);
        assert_eq!(limits.select(&[], true, true), Next::Claude(0));
        assert_eq!(limits.select(&[0], true, true), Next::Pinned);
        assert_eq!(limits.select(&[], false, false), Next::Claude(0));
        assert_eq!(limits.select(&[0], false, false), Next::Failed);
        assert_eq!(limits.select(&[0], true, false), Next::Pinned);
    }

    #[test]
    fn picks_the_first_available_account_once_and_the_earliest_reset() {
        let limits = Limits(vec![Some(200), None, None]);
        assert_eq!(limits.available(&[]), Some(1));
        assert_eq!(limits.available(&[1]), Some(2));
        assert_eq!(limits.available(&[1, 2]), None);
        assert_eq!(limits.until(), None);
        let all = Limits(vec![Some(200), Some(100)]);
        assert_eq!(all.available(&[]), None);
        assert_eq!(all.until(), Some(100));
        assert_eq!(Limits(vec![None, Some(100)]).available(&[]), Some(0));
    }

    #[test]
    fn formats_the_reset_in_utc() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(1_791_900_300), "2026-10-13 14:05 UTC");
        assert_eq!(utc(951_825_600), "2000-02-29 12:00 UTC");
        assert_eq!(
            switched(Some(0)),
            "Claude usage limit reached → switching to Codex until 1970-01-01 00:00 UTC"
        );
        assert_eq!(
            switched(None),
            "Claude usage limit reached → switching to Codex"
        );
    }

    #[test]
    fn finds_binaries_by_path_or_name() {
        assert!(locate("/bin/sh", None).is_some());
        assert!(locate("sh", None).is_some());
        assert!(locate("/nonexistent/codex", None).is_none());
        assert!(locate("mothership-no-such-binary", None).is_none());
    }

    #[test]
    fn looks_for_a_bare_name_on_the_agents_path() {
        assert!(locate("sh", Some("/nowhere:/bin")).is_some());
        assert!(locate("sh", Some("/nowhere")).is_none());
        // A path to a file is not looked for on any `PATH`.
        assert!(locate("/bin/sh", Some("/nowhere")).is_some());
    }

    /// A fresh directory holding `name`s: an executable `run`, a plain `doc` or a dangling link.
    fn dir_with(name: &str, files: &[(&str, &str)]) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("mothership-locate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, kind) in files {
            let at = dir.join(file);
            if *kind == "link" {
                std::os::unix::fs::symlink(dir.join("nowhere"), &at).unwrap();
            } else {
                std::fs::write(&at, "#!/bin/sh\n").unwrap();
                let mode = if *kind == "run" { 0o755 } else { 0o644 };
                std::fs::set_permissions(&at, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        dir
    }

    #[test]
    fn takes_the_first_executable_on_path() {
        let first = dir_with("first", &[("claude", "run")]);
        let later = dir_with("later", &[("claude", "run")]);
        let path = format!("{}:{}", first.display(), later.display());
        // A directory put in front, as the reply wrappers' are, wins.
        assert_eq!(locate("claude", Some(&path)), Some(first.join("claude")));
        assert_eq!(
            locate("claude", Some(&later.display().to_string())),
            Some(later.join("claude"))
        );
        for dir in [first, later] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn skips_what_cannot_run() {
        let plain = dir_with("plain", &[("claude", "doc")]);
        let dangling = dir_with("dangling", &[("claude", "link")]);
        let runnable = dir_with("runnable", &[("claude", "run")]);
        let path = [&plain, &dangling, &runnable]
            .map(|d| d.display().to_string())
            .join(":");
        assert_eq!(locate("claude", Some(&path)), Some(runnable.join("claude")));
        for dir in [&plain, &dangling] {
            let file = dir.join("claude").display().to_string();
            assert!(locate(&file, None).is_none(), "{file}");
            assert!(locate("claude", Some(&dir.display().to_string())).is_none());
        }
        for dir in [plain, dangling, runnable] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
