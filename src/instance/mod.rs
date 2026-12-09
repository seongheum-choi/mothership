//! What every turn gets of the instance, whichever surface it is for: the settings, the store
//! and the reloaded repository list, the workspace locks and the drain, the usage limit, and
//! (in `agent.rs`, `bins.rs` and `tmp.rs`) the `Launch` a surface's `Place` becomes, the CLIs
//! it runs and its temporary directory.

mod agent;
mod bins;
mod tmp;

pub use tmp::TmpRoot;

use crate::{
    agent::limit,
    config::{Config, Live, ModelDefaults},
    github::UserToken,
    repos::Repo,
    review::warn_without_gerrit,
    shared::Runner,
    store::Store,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// Called with the repository list each time a reload changes it.
pub type OnRepos = Box<dyn Fn(&[Repo]) + Send + Sync>;

pub struct Instance {
    /// Settings read at startup.
    pub cfg: Arc<Config>,
    /// The repository list and model defaults, reloaded when their files change.
    pub live: Arc<Live>,
    /// Shared with the work it starts in the background (see [`crate::host::MiseInstall`]).
    pub store: Arc<Store>,
    /// Where each session's `TMPDIR` is.
    pub tmp: TmpRoot,
    /// What `sandbox` runs start their containers through, and whether mothership started it.
    pub container_runtime: Arc<crate::host::Runtime>,
    /// The GitHub App user token agents get as `GH_TOKEN`, when `GITHUB_APP_CLIENT_ID` is set.
    pub github_user: Option<Arc<UserToken>>,
    /// The reply wrappers' directories: first on agents' `PATH`, and readable to them.
    bin_dirs: Vec<PathBuf>,
    /// What else follows a changed repository list: GitHub origins and Gerrit projects.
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
        github_user: Option<Arc<UserToken>>,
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
            cfg,
            live,
            store,
            tmp,
            github_user,
            bin_dirs,
            on_repos,
            workspace_locks: Mutex::default(),
            draining: AtomicBool::new(false),
            missing_bins: Mutex::default(),
        };
        instance.check_bins();
        instance
    }

    /// The repositories in effect now; hold on to the list for a consistent view.
    pub fn repos(&self) -> Arc<Vec<Repo>> {
        self.live.repos()
    }

    /// Picks up changes to `repos.json` and `.env` before an event is routed, so the next turn
    /// sees them. GitHub origins and Gerrit projects follow a changed repository list. The CLIs
    /// are looked for again too, since one can go missing without a settings change.
    pub fn refresh(&self) {
        let repos = self.live.refresh();
        self.check_bins();
        let Some(repos) = repos else {
            return;
        };
        warn_without_gerrit(&repos, self.cfg.review, self.cfg.gerrit.is_some());
        (self.on_repos)(&repos);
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
        let resets_at = self.store.read(|s| s.claude_resets_at)?;
        let applies = limit::applies(decided, resets_at, crate::store::now_secs());
        (applies && self.codex_installed()).then_some(resets_at)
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

    pub fn set_draining(&self, on: bool) {
        self.draining.store(on, Ordering::Relaxed);
    }
}
