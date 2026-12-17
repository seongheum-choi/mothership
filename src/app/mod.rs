//! The composition root: the surfaces and review systems built on one [`Instance`], and the
//! HTTP surface (`router.rs`, `/status` in `status.rs`).

mod router;
mod status;

use crate::{
    config::{Config, Live},
    instance::{Instance, TmpRoot},
    linear::Linear,
    review::warn_without_gerrit,
    review::{
        gerrit::Gerrit,
        github::{GitHub, UserToken},
    },
    session::Registry,
    store::Store,
    zulip::Zulip,
};
use anyhow::{Context, Result};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub struct App {
    /// Settings read at startup: the instance's own.
    pub cfg: Arc<Config>,
    pub http: reqwest::Client,
    /// The instance's store.
    pub store: Arc<Store>,
    /// The repository list and model defaults, reloaded when their files change.
    pub live: Arc<Live>,
    /// What every turn gets, which each surface's [`Registry`] holds too.
    pub instance: Arc<Instance>,
    /// The Linear surface, which its routes, review and the control socket hold beside its
    /// sessions' turns.
    pub linear_surface: Arc<Linear>,
    pub linear: Arc<Registry<Linear>>,
    /// The Zulip surface its routes hold, when Zulip is on.
    pub zulip_surface: Option<Arc<Zulip>>,
    pub zulip: Option<Arc<Registry<Zulip>>>,
    pub github: Option<Arc<GitHub>>,
    pub gerrit: Option<Arc<Gerrit>>,
    /// The GitHub App user token agents get as `GH_TOKEN`, when `GITHUB_APP_CLIENT_ID` is set.
    pub github_user: Option<Arc<UserToken>>,
}

impl App {
    pub fn new(cfg: Config) -> Result<Arc<Self>> {
        let proxy = cfg
            .gerrit
            .as_ref()
            .map(|gerrit| {
                crate::review::gerrit::proxy::start(gerrit, crate::host::gerrit_socket(&cfg))
            })
            .transpose()
            .context("starting the Gerrit proxy")?;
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
        let store = Arc::new(Store::open(
            cfg.home.join("state.json"),
            cfg.accounts.limit_keys(),
        )?);
        if let Some(seed) = &cfg.linear.seed_tokens {
            store.seed_linear_tokens(seed);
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
        let bin_dirs = bin_dirs(github.as_deref(), gerrit.as_deref());
        let github_user = (cfg.github_app.clone())
            .map(|c| Arc::new(UserToken::new(c, http.clone(), Arc::clone(&store))));
        let instance = Arc::new(Instance::new(
            Arc::clone(&cfg),
            Arc::clone(&live),
            Arc::clone(&store),
            tmp,
            crate::instance::TurnEnv {
                github: github_env(github_user.clone()),
                gerrit: proxy,
            },
            bin_dirs.clone(),
            on_repos(&cfg, github.clone(), gerrit.clone()),
        ));
        let settings = crate::linear::Settings::of(&cfg, bin_dirs, instance.git_env());
        let linear_surface = Arc::new(Linear::new(
            api,
            settings,
            Arc::clone(&live),
            Arc::clone(&store),
        ));
        let linear = Arc::new(Registry::new(
            Arc::clone(&linear_surface),
            Arc::clone(&instance),
        ));
        let zulip_surface = (cfg.zulip.clone()).map(|z| {
            let (live, store) = (Arc::clone(&live), Arc::clone(&store));
            Arc::new(Zulip::new(z, http.clone(), &cfg, live, store))
        });
        let zulip = (zulip_surface.as_ref())
            .map(|z| Arc::new(Registry::new(Arc::clone(z), Arc::clone(&instance))));
        Ok(Arc::new(Self {
            cfg,
            http,
            store,
            live,
            instance,
            linear_surface,
            linear,
            zulip_surface,
            zulip,
            github,
            gerrit,
            github_user,
        }))
    }

    /// What the control socket's requests get.
    pub fn control(&self) -> crate::cli::control::Control {
        crate::cli::control::Control {
            linear: Arc::clone(&self.linear_surface),
            turns: Arc::clone(&self.linear),
            instance: Arc::clone(&self.instance),
        }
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

/// The GitHub App user token as `GH_TOKEN`, when there is one; without it agents keep
/// `AGENT_ENV`'s.
fn github_env(user: Option<Arc<UserToken>>) -> crate::instance::GithubEnv {
    Box::new(move || {
        let user = user.clone();
        Box::pin(async move {
            let Some(user) = user else { return Vec::new() };
            let token = crate::review::github::user_token::for_turn(&user).await;
            token
                .map(|t| ("GH_TOKEN".to_string(), t))
                .into_iter()
                .collect()
        })
    })
}

/// The directories of the reply wrappers of GitHub feedback and Gerrit, those that are on.
fn bin_dirs(github: Option<&GitHub>, gerrit: Option<&Gerrit>) -> Vec<PathBuf> {
    let github = github.map(|g| g.bin_dir.clone());
    let gerrit = gerrit.map(|g| g.bin_dir.clone());
    github.into_iter().chain(gerrit).collect()
}

/// The review backend warning, GitHub origins and Gerrit projects, following each change to the
/// repository list.
fn on_repos(
    cfg: &Config,
    github: Option<Arc<GitHub>>,
    gerrit: Option<Arc<Gerrit>>,
) -> crate::instance::OnRepos {
    // Only a Gerrit that hears reviews keeps projects.
    let gerrit = gerrit.zip(
        (cfg.gerrit.as_ref())
            .filter(|c| c.webhook_token.is_some())
            .map(|c| c.url.clone()),
    );
    let (review, gerrit_on) = (cfg.review, cfg.gerrit.is_some());
    Box::new(move |repos| {
        warn_without_gerrit(repos, review, gerrit_on);
        if let Some(github) = &github {
            github.set_repos(repos);
        }
        if let Some((gerrit, url)) = &gerrit {
            gerrit.set_repos(url, repos);
        }
    })
}
