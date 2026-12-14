//! What every turn gets of the instance, whichever surface it is for: the settings, the store
//! and the reloaded repository list, the workspace locks and the drain, the usage limit, and
//! (in `agent.rs`, `bins.rs` and `tmp.rs`) the `Launch` a surface's `Place` becomes, the CLIs
//! it runs and its temporary directory.

mod agent;
mod bins;
pub mod mcp;
mod tmp;
mod turn_dir;

pub use tmp::TmpRoot;

use crate::{
    agent::limit,
    config::{Config, Live, ModelDefaults, repos::Repo},
    shared::{Runner, SessionRec},
    store::Store,
};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Called with the repository list each time a reload changes it.
pub type OnRepos = Box<dyn Fn(&[Repo]) + Send + Sync>;

/// The variables each turn's agent gets fresh at its launch, in place of those `AGENT_ENV`
/// forwarded: the GitHub App user token as `GH_TOKEN`, refreshed when it is close to expiring.
pub type TurnEnv =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<(String, String)>> + Send>> + Send + Sync>;

pub struct Instance {
    /// Settings read at startup.
    cfg: Arc<Config>,
    /// The repository list and model defaults, reloaded when their files change.
    live: Arc<Live>,
    /// Shared with the work it starts in the background (see [`crate::host::MiseInstall`]).
    store: Arc<Store>,
    /// Where each session's `TMPDIR` is.
    tmp: TmpRoot,
    /// What `sandbox` runs start their containers through, and whether mothership started it.
    container_runtime: Arc<crate::host::Runtime>,
    /// The proxy that holds host runs and Codex turns to `allowed-domains`.
    egress: Arc<crate::host::Egress>,
    /// What each turn's agent gets fresh at its launch, which the composition root decides.
    turn_env: TurnEnv,
    /// The reply wrappers' directories: first on agents' `PATH`, and readable to them.
    bin_dirs: Vec<PathBuf>,
    /// What else follows a changed repository list, which the composition root decides.
    on_repos: OnRepos,
    /// Sessions on the same issue share a worktree; one agent at a time per workspace.
    workspace_locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// New turns wait for a restart instead of starting (SIGUSR1, until SIGUSR2).
    draining: AtomicBool,
    /// The settings whose CLI was missing at the last look, so each is logged once.
    missing_bins: Mutex<Vec<&'static str>>,
}

impl Instance {
    /// The instance on its settings, store and repository list, logging the CLIs it cannot
    /// find.
    pub fn new(
        cfg: Arc<Config>,
        live: Arc<Live>,
        store: Arc<Store>,
        tmp: TmpRoot,
        turn_env: TurnEnv,
        bin_dirs: Vec<PathBuf>,
        on_repos: OnRepos,
    ) -> Self {
        let instance = Self {
            container_runtime: Arc::new(crate::host::Runtime::new(
                cfg.agent.container_runtime.clone(),
                cfg.agent.container_start.clone(),
                cfg.agent.container_stop.clone(),
                cfg.agent.container_idle,
            )),
            egress: Arc::new(crate::host::Egress::start(&cfg)),
            cfg,
            live,
            store,
            tmp,
            turn_env,
            bin_dirs,
            on_repos,
            workspace_locks: Mutex::default(),
            draining: AtomicBool::new(false),
            missing_bins: Mutex::default(),
        };
        instance.check_bins();
        instance
    }

    /// Puts the variables [`TurnEnv`] gives this turn in `env`, in place of those `AGENT_ENV`
    /// forwarded.
    pub async fn set_turn_env(&self, env: &mut Vec<(String, String)>) {
        replace_env(env, (self.turn_env)().await);
    }

    /// The repositories in effect now; hold on to the list for a consistent view.
    pub fn repos(&self) -> Arc<Vec<Repo>> {
        self.live.repos()
    }

    /// Picks up changes to `repos.json` and `.env` before an event is routed, so the next turn
    /// sees them. A changed repository list goes to `on_repos`. The CLIs
    /// are looked for again too, since one can go missing without a settings change.
    pub fn refresh(&self) {
        let repos = self.live.refresh();
        self.check_bins();
        if let Some(repos) = repos {
            (self.on_repos)(&repos);
        }
    }

    /// The runner of a turn no narrower scope decides: the instance's as the last [`Self::refresh`]
    /// read `.env`, or Codex while Claude Code's usage limit lasts.
    pub fn runner(&self) -> Runner {
        if self.claude_limited_until().is_some() {
            Runner::Codex
        } else {
            self.models().runner
        }
    }

    /// When Claude Code's usage limit resets, while it moves this instance's turns to Codex.
    pub fn claude_limited_until(&self) -> Option<u64> {
        self.claude_limit(self.models().runner)
    }

    /// When Claude Code's usage limit resets, while it moves a turn that `decided` would run
    /// to Codex.
    pub fn claude_limit(&self, decided: Runner) -> Option<u64> {
        let resets_at = self.store.claude_resets_at()?;
        let applies = limit::applies(decided, resets_at, crate::store::now_secs());
        (applies && self.codex_installed()).then_some(resets_at)
    }

    /// Session `key`'s own directory: its progress file and the runs it asks mothership for.
    pub fn session_dir(&self, key: &str) -> PathBuf {
        self.cfg.session_dir(key)
    }

    /// Runs `repo`'s `after_worktree_remove` for the worktree `removed` that session `sid`
    /// used, with `env` as the agent's environment (see [`crate::host::after_worktree_remove`]).
    pub async fn after_worktree_remove(
        &self,
        env: &[(String, String)],
        sid: &str,
        repo: &Repo,
        removed: &Path,
    ) {
        crate::host::after_worktree_remove(&self.cfg, &self.egress, env, sid, repo, removed).await;
    }

    /// Session `key`'s record, as the store has it now.
    pub fn session(&self, key: &str) -> Option<SessionRec> {
        self.store.session(key)
    }

    /// Changes session `key`'s record, if there is one.
    pub fn update_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> Option<T> {
        self.store.update_session(key, f)
    }

    /// Changes session `key`'s record, starting an empty one if there is none.
    pub fn upsert_session<T>(&self, key: &str, f: impl FnOnce(&mut SessionRec) -> T) -> T {
        self.store.upsert_session(key, f)
    }

    /// Records that Claude Code reported its usage limit, resetting at `reported`.
    pub fn note_claude_limit(&self, reported: u64) {
        self.store.note_claude_limit(reported);
    }

    /// The instance's model defaults as of the last [`Self::refresh`]; every entry point that
    /// cares refreshes once and then reads.
    pub fn models(&self) -> ModelDefaults {
        self.live.models()
    }

    pub async fn lock_workspace(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .workspace_locks
            .lock()
            .expect("workspace lock map poisoned")
            .entry(path.to_path_buf())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::Relaxed)
    }

    /// Holds new turns for a restart, until [`Self::end_drain`].
    pub fn start_drain(&self) {
        self.draining.store(true, Ordering::Relaxed);
        tracing::info!("draining: new turns wait for the restart");
    }

    /// Lets new turns start again; the caller runs those the drain held.
    pub fn end_drain(&self) {
        self.draining.store(false, Ordering::Relaxed);
        tracing::info!("drain ended; running the turns it held");
    }
}

fn replace_env(env: &mut Vec<(String, String)>, vars: Vec<(String, String)>) {
    for (key, value) in vars {
        env.retain(|(k, _)| *k != key);
        env.push((key, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_forwarded_variable() {
        let mut env = vec![
            ("GH_TOKEN".into(), "pat".into()),
            ("PATH".into(), "/bin".into()),
        ];
        replace_env(&mut env, vec![("GH_TOKEN".into(), "ghu".into())]);
        assert_eq!(
            env,
            [
                ("PATH".into(), "/bin".into()),
                ("GH_TOKEN".into(), "ghu".into())
            ]
        );
    }
}
