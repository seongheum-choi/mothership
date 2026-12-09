//! Shared state and the HTTP surface; what each agent process gets is in `agent.rs`, `/status`
//! in `status.rs`.

mod agent;
mod bins;
mod router;
mod status;
mod tmp;

pub use tmp::TmpRoot;

use crate::{
    agent::limit,
    config::{Config, Live, ModelDefaults},
    gerrit::Gerrit,
    github::{GitHub, UserToken},
    linear::Linear,
    repos::Repo,
    review::warn_without_gerrit,
    session::Registry,
    shared::Runner,
    store::Store,
    zulip::Zulip,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub struct App {
    /// Settings read at startup; the surfaces share them.
    pub cfg: Arc<Config>,
    /// The repository list and model defaults, reloaded when their files change.
    live: Arc<Live>,
    pub http: reqwest::Client,
    /// Shared with the work it starts in the background (see [`crate::host::MiseInstall`]).
    pub store: Arc<Store>,
    pub linear: Arc<Registry<Linear>>,
    pub zulip: Option<Arc<Registry<Zulip>>>,
    pub github: Option<Arc<GitHub>>,
    /// The GitHub App user token agents get as `GH_TOKEN`, when `GITHUB_APP_CLIENT_ID` is set.
    pub github_user: Option<Arc<UserToken>>,
    pub gerrit: Option<Arc<Gerrit>>,
    /// Where each session's `TMPDIR` is.
    pub tmp: TmpRoot,
    /// What `sandbox` runs start their containers through, and whether mothership started it.
    pub container_runtime: Arc<crate::host::Runtime>,
    /// Sessions on the same issue share a worktree; one agent at a time per workspace.
    workspace_locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// New turns wait for a restart instead of starting (SIGUSR1, until SIGUSR2).
    draining: AtomicBool,
    /// The settings whose CLI was missing at the last look, so each is logged once.
    missing_bins: Mutex<Vec<&'static str>>,
}

impl App {
    pub fn new(cfg: Config) -> Result<Arc<Self>> {
        let cfg = Arc::new(cfg);
        std::fs::create_dir_all(&cfg.home)
            .with_context(|| format!("creating {}", cfg.home.display()))?;
        // mothership's own user, who made or owns its home; `std` has no `getuid`.
        let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&cfg.home)?);
        let tmp = TmpRoot::for_instance(&cfg.home, uid);
        match tmp.check() {
            Err(e) if std::env::var_os("MOTHERSHIP_ALLOW_LONG_TMPDIR").is_some() => {
                tracing::warn!("{e:#}");
            }
            checked => checked?,
        }
        let store = Arc::new(Store::open(cfg.home.join("state.json"))?);
        if store.read(|s| s.linear.access_token.is_empty())
            && let Some(seed) = &cfg.linear.seed_tokens
        {
            store.update(|s| s.linear = seed.clone());
        }
        let live = Arc::new(Live::load(&cfg.home, &cfg.user_home)?);
        warn_without_gerrit(&live.repos(), cfg.review, cfg.gerrit.is_some());
        let github = cfg
            .github
            .as_ref()
            .map(|_| GitHub::new(&live.repos(), &cfg.home).map(Arc::new))
            .transpose()
            .context("setting up GitHub feedback")?;
        let gerrit = cfg
            .gerrit
            .as_ref()
            .map(|gerrit| Gerrit::new(gerrit, &live.repos(), &cfg.home).map(Arc::new))
            .transpose()
            .context("setting up Gerrit")?;
        let http = reqwest::Client::new();
        let api = crate::linear::Api::new(
            cfg.linear.clone(),
            &cfg.base_url,
            http.clone(),
            Arc::clone(&store),
        );
        let bin_dirs = agent::bin_dirs(github.as_deref(), gerrit.as_deref());
        let settings = crate::linear::Settings::of(&cfg, bin_dirs);
        let linear = Linear::new(api, settings, Arc::clone(&live));
        let linear = Arc::new(Registry::new(linear));
        let zulip = (cfg.zulip.clone()).map(|z| {
            let (live, store) = (Arc::clone(&live), Arc::clone(&store));
            Arc::new(Registry::new(Zulip::new(
                z,
                http.clone(),
                &cfg,
                live,
                store,
            )))
        });
        let github_user = (cfg.github_app.clone())
            .map(|c| Arc::new(UserToken::new(c, http.clone(), Arc::clone(&store))));
        let app = Arc::new(Self {
            live,
            zulip,
            http,
            store,
            linear,
            github,
            github_user,
            gerrit,
            tmp,
            container_runtime: Arc::new(crate::host::Runtime::new(
                cfg.agent.container_runtime.clone(),
                cfg.agent.container_start.clone(),
                cfg.agent.container_stop.clone(),
                cfg.agent.container_idle,
            )),
            workspace_locks: Mutex::default(),
            draining: AtomicBool::new(false),
            missing_bins: Mutex::default(),
            cfg,
        });
        app.check_bins();
        Ok(app)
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
        if let Some(github) = &self.github {
            github.set_repos(&repos);
        }
        if let (Some(gerrit), Some(cfg)) = (&self.gerrit, &self.cfg.gerrit)
            && cfg.webhook_token.is_some()
        {
            gerrit.set_repos(cfg, &repos);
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

    fn busy(&self) -> bool {
        self.linear.busy() || self.zulip.as_ref().is_some_and(|z| z.busy())
    }

    /// Stops every running session and waits for their agent process trees to be killed,
    /// giving up after `grace`.
    pub async fn shutdown(&self, grace: Duration) {
        let stopped = self.linear.stop_all() + self.zulip.as_ref().map_or(0, |z| z.stop_all());
        if stopped == 0 {
            return;
        }
        tracing::info!(
            "stopping {stopped} running session(s), up to {}s",
            grace.as_secs()
        );
        let drained = async {
            while self.busy() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(grace, drained).await.is_err() {
            tracing::warn!("grace period elapsed; exiting with sessions still stopping");
        }
    }
}
