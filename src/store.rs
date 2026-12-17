//! Durable state: Linear OAuth tokens, the GitHub App user token and per-session bookkeeping,
//! in `<home>/state.json`. Only `Store`'s methods know how the file is laid out; each takes
//! or changes one part of it, so what must change together does so under one lock.

use crate::shared::{SessionRec, Tokens, UserTokens};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Serialize, Deserialize, Default)]
struct State {
    #[serde(default)]
    linear: Tokens,
    #[serde(default)]
    sessions: HashMap<String, SessionRec>,
    /// Legacy single-account reset, assigned to the first account on upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_resets_at: Option<u64>,
    #[serde(default)]
    claude_limits: HashMap<String, u64>,
    /// The GitHub App user token agents get as `GH_TOKEN`, from the device flow login.
    #[serde(default)]
    github_user: Option<UserTokens>,
    /// By repository name, the hash of the default branch's mise config last installed for
    /// `mise_install`.
    #[serde(default)]
    mise_installed: HashMap<String, String>,
}

pub struct Store {
    path: PathBuf,
    state: Mutex<State>,
    accounts: Vec<String>,
}

impl Store {
    pub fn open(path: PathBuf, accounts: Vec<String>) -> anyhow::Result<Self> {
        let mut state: State = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        if let Some(at) = state.claude_resets_at.take() {
            state.claude_limits.insert(accounts[0].clone(), at);
        }
        state.claude_limits.retain(|id, _| accounts.contains(id));
        state.sessions.values_mut().for_each(upgrade);
        Ok(Self {
            path,
            accounts,
            state: Mutex::new(state),
        })
    }

    fn read<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.state.lock().expect("store lock poisoned"))
    }

    /// Applies `f` and persists the result. A failed write is logged, not returned: the
    /// in-memory state stays authoritative and the next update retries the write.
    fn update<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.state.lock().expect("store lock poisoned");
        let out = f(&mut state);
        let written = serde_json::to_vec_pretty(&*state)
            .map_err(std::io::Error::from)
            .and_then(|bytes| write_private(&self.path, &bytes));
        if let Err(e) = written {
            tracing::error!("saving {}: {e}", self.path.display());
        }
        out
    }

    pub fn linear_tokens(&self) -> Tokens {
        self.read(|s| s.linear.clone())
    }

    pub fn set_linear_tokens(&self, tokens: Tokens) {
        self.update(|s| s.linear = tokens);
    }

    /// Stores `seed`, the configured tokens, unless a Linear token is stored already.
    pub fn seed_linear_tokens(&self, seed: &Tokens) {
        self.update(|s| {
            if s.linear.access_token.is_empty() {
                s.linear = seed.clone();
            }
        });
    }

    /// The GitHub App user token agents get as `GH_TOKEN`, from the device flow login.
    pub fn github_user(&self) -> Option<UserTokens> {
        self.read(|s| s.github_user.clone())
    }

    pub fn set_github_user(&self, tokens: Option<UserTokens>) {
        self.update(|s| s.github_user = tokens);
    }

    /// When Claude Code's usage limit resets (Unix seconds), as the turn that hit it said.
    pub fn claude_limits(&self, now: u64) -> Vec<Option<u64>> {
        self.read(|s| {
            self.accounts
                .iter()
                .map(|id| s.claude_limits.get(id).copied().filter(|at| *at > now))
                .collect()
        })
    }

    /// Records a reset at `reported`, keeping the later of it and the one stored: two sessions
    /// hitting the limit at once would otherwise leave whichever wrote last, shortening the wait.
    pub fn note_claude_limit(&self, index: usize, reported: u64) {
        let id = &self.accounts[index];
        self.update(|s| {
            let at = later(s.claude_limits.get(id).copied(), reported);
            s.claude_limits.insert(id.clone(), at);
        });
    }

    /// The hash of repository `repo`'s mise config last installed for `mise_install`.
    pub fn mise_installed(&self, repo: &str) -> Option<String> {
        self.read(|s| s.mise_installed.get(repo).cloned())
    }

    pub fn set_mise_installed(&self, repo: &str, hash: String) {
        self.update(|s| s.mise_installed.insert(repo.to_string(), hash));
    }
}

fn later(current: Option<u64>, reported: u64) -> u64 {
    current.map_or(reported, |at| at.max(reported))
}

/// Atomic 0600 write: readers see the old file or the new one, never a partial one.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", random_hex(4)));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(bytes)?;
    std::fs::rename(&tmp, path)
}

/// Removes the file `path` (a link itself, not its target) if it is there.
pub fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .expect("/dev/urandom is readable");
    buf.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A session key as a single file or directory name.
pub fn file_name(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl Store {
    /// A copy of session `key`'s record.
    pub fn session(&self, key: &str) -> Option<SessionRec> {
        self.read(|s| s.sessions.get(key).cloned())
    }

    /// What `f` reads of the records, by session key, without copying them.
    pub fn read_sessions<T>(&self, f: impl FnOnce(&HashMap<String, SessionRec>) -> T) -> T {
        self.read(|s| f(&s.sessions))
    }

    /// Copies of the records `keep` accepts, by session key.
    pub fn sessions_where(
        &self,
        keep: impl Fn(&SessionRec) -> bool,
    ) -> HashMap<String, SessionRec> {
        self.read(|s| {
            (s.sessions.iter())
                .filter(|(_, rec)| keep(rec))
                .map(|(key, rec)| (key.clone(), rec.clone()))
                .collect()
        })
    }

    /// Records session `key` as `rec`, replacing any record it had.
    pub fn insert_session(&self, key: &str, rec: SessionRec) {
        self.update(|s| s.sessions.insert(key.to_string(), rec));
    }

    /// Applies `f` to session `key`'s record and saves it; `None`, changing nothing, when there
    /// is no such session.
    pub fn update_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> Option<T> {
        self.update(|s| s.sessions.get_mut(key).map(f))
    }

    /// Applies `f` to session `key`'s record, starting an empty one when there is none, and
    /// saves it.
    pub fn upsert_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> T {
        self.update(|s| f(s.sessions.entry(key.to_string()).or_default()))
    }

    /// Applies `f` to every record in one change saved once.
    pub fn update_each_session(&self, f: impl FnMut(&mut SessionRec)) {
        self.update(|s| s.sessions.values_mut().for_each(f));
    }

    /// Applies `f` to every record, by session key, in one change saved once, and collects
    /// what it returns.
    pub fn update_sessions<T>(
        &self,
        mut f: impl FnMut(&str, &mut SessionRec) -> Option<T>,
    ) -> Vec<T> {
        self.update(|s| {
            (s.sessions.iter_mut())
                .filter_map(|(key, rec)| f(key, rec))
                .collect()
        })
    }
}

/// Moves the single session id of a record from before per-runner ids into place.
fn upgrade(rec: &mut SessionRec) {
    if let Some(id) = rec.agent_session_id.take() {
        let runner = rec.agent_runner.take().unwrap_or_default();
        rec.agent_sessions.entry(runner).or_insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::Runner;

    fn load(json: &str) -> SessionRec {
        let mut rec: SessionRec = serde_json::from_str(json).unwrap();
        upgrade(&mut rec);
        rec
    }

    #[test]
    fn keeps_a_session_per_runner() {
        let mut rec = load(r#"{"claude_session_id":"c1"}"#);
        assert_eq!(rec.resume(Runner::Claude).as_deref(), Some("c1"));
        assert_eq!(rec.resume(Runner::Codex), None);
        rec.set_resume(Runner::Codex, "t1".into());
        assert_eq!(rec.resume(Runner::Codex).as_deref(), Some("t1"));
        assert_eq!(rec.resume(Runner::Claude).as_deref(), Some("c1"));
        let saved = serde_json::to_value(&rec).unwrap();
        assert_eq!(
            saved["agent_sessions"],
            serde_json::json!({"claude":"c1","codex":"t1"})
        );
        assert!(saved.get("agent_session_id").is_none(), "{saved}");
        assert_eq!(load(&saved.to_string()).agent_sessions, rec.agent_sessions);
    }

    #[test]
    fn upgrades_the_single_id_of_its_runner() {
        let rec = load(r#"{"agent_session_id":"t1","agent_runner":"codex"}"#);
        assert_eq!(rec.resume(Runner::Codex).as_deref(), Some("t1"));
        assert_eq!(rec.resume(Runner::Claude), None);
        assert!(load("{}").agent_sessions.is_empty());
    }

    #[test]
    fn reads_and_keeps_an_existing_state_file() {
        let dir = std::env::temp_dir().join(format!("mothership-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        let old = serde_json::json!({
            "linear": {"access_token": "lin", "refresh_token": "r"},
            "sessions": {"s1": {"issue_id": "i1", "held": "later", "claude_session_id": "c1"}},
            "claude_resets_at": 200,
            "claude_limits": {"retired": 300},
            "github_user": {"access_token": "gh", "expires_at": null},
            "mise_installed": {"app": "h1"},
        });
        std::fs::write(&path, old.to_string()).unwrap();
        let store = Store::open(path.clone(), vec!["first".into(), "second".into()]).unwrap();
        assert_eq!(store.linear_tokens().access_token, "lin");
        assert_eq!(store.github_user().unwrap().access_token, "gh");
        assert_eq!(store.mise_installed("app").as_deref(), Some("h1"));
        let rec = store.session("s1").unwrap();
        assert_eq!(rec.resume(Runner::Claude).as_deref(), Some("c1"));
        store.note_claude_limit(0, 100);
        store.note_claude_limit(1, 150);
        assert_eq!(store.claude_limits(150), [Some(200), None]);
        let reopened = Store::open(path.clone(), vec!["second".into(), "first".into()]).unwrap();
        assert_eq!(reopened.claude_limits(0), [Some(150), Some(200)]);
        let held = store.update_sessions(|key, rec| Some((key.to_string(), rec.held.take()?)));
        assert_eq!(held, [("s1".to_string(), "later".to_string())]);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["linear"], old["linear"]);
        assert!(saved.get("claude_resets_at").is_none());
        assert_eq!(
            saved["claude_limits"],
            serde_json::json!({"first": 200, "second": 150})
        );
        assert_eq!(saved["mise_installed"], old["mise_installed"]);
        assert_eq!(saved["sessions"]["s1"]["agent_sessions"]["claude"], "c1");
        assert!(saved["sessions"]["s1"]["held"].is_null());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_replace_the_file_whole_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mothership-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "tokens never readable by others");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file left behind");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keeps_the_later_reset() {
        assert_eq!(later(None, 100), 100);
        assert_eq!(later(Some(200), 100), 200);
        assert_eq!(later(Some(100), 200), 200);
    }

    #[test]
    fn session_keys_become_one_safe_file_name() {
        assert_eq!(file_name("9f3c-a1.b"), "9f3c-a1.b");
        assert_eq!(file_name("zulip:12:a/../b c"), "zulip_12_a_.._b_c");
    }
}
