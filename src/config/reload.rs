//! Settings that change without a restart: the repository list from `<home>/repos.json` (or
//! `REPO_PATH`/`BASE_BRANCH`) and the runner and model defaults, re-read when `repos.json` or
//! `.env` changes. Other `.env` keys are read once at startup, so a change to one is only logged.

use super::repos::Repo;
use super::{Config, model::ModelDefaults, vars::Vars};
use crate::shared::ReviewBackend;
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::SystemTime,
};

/// The `.env` keys a reload applies; every other key needs a restart.
const HOT_KEYS: &[&str] = &[
    "REPO_PATH",
    "BASE_BRANCH",
    "AGENT_RUNNER",
    "CLAUDE_MODEL",
    "CLAUDE_FALLBACK_MODEL",
    "CLAUDE_EFFORT",
];

/// Modification times of `repos.json` and `.env`; `None` for a missing file.
#[derive(Clone, Copy, Default, PartialEq)]
struct Stamps {
    repos: Option<SystemTime>,
    env: Option<SystemTime>,
}

impl Stamps {
    fn read(home: &Path) -> Self {
        let mtime = |name: &str| {
            std::fs::metadata(home.join(name))
                .and_then(|m| m.modified())
                .ok()
        };
        Self {
            repos: mtime("repos.json"),
            env: mtime(".env"),
        }
    }
}

struct Seen {
    stamps: Stamps,
    /// `.env` as last read, which the next reading is compared with.
    vars: Vars,
}

/// The repository list in effect, replaced whole so a turn keeps the one it started with, the
/// runner and model defaults.
pub struct Live {
    home: PathBuf,
    user_home: PathBuf,
    /// `REVIEW_BACKEND` and `GERRIT_URL`, read once at startup, which a Gerrit repository's
    /// origin is checked against.
    review: ReviewBackend,
    gerrit_url: Option<String>,
    repos: RwLock<Arc<Vec<Repo>>>,
    models: RwLock<ModelDefaults>,
    seen: Mutex<Seen>,
}

impl Live {
    /// Loads the repository list at startup, where a broken one is an error.
    pub fn load(cfg: &Config) -> Result<Self> {
        let (home, user_home) = (&cfg.home, &cfg.user_home);
        let stamps = Stamps::read(home);
        let vars = Vars::load(home);
        let gerrit_url = cfg.gerrit.as_ref().map(|g| g.url.clone());
        let repos = load_repos(&vars, home, user_home)?;
        super::repos::check_gerrit(&repos, cfg.review, gerrit_url.as_deref())?;
        Ok(Self {
            home: home.clone(),
            user_home: user_home.clone(),
            review: cfg.review,
            gerrit_url,
            repos: RwLock::new(Arc::new(repos)),
            models: RwLock::new(ModelDefaults::from_vars(&vars)),
            seen: Mutex::new(Seen { stamps, vars }),
        })
    }

    pub fn repos(&self) -> Arc<Vec<Repo>> {
        self.repos.read().expect("repository list poisoned").clone()
    }

    pub fn models(&self) -> ModelDefaults {
        self.models.read().expect("model defaults poisoned").clone()
    }

    /// Reloads when `repos.json` or `.env` changed since the last look, and returns the new
    /// repository list if it differs. A list that fails to load is logged and the current one
    /// kept; the times are recorded either way, so a broken file is reported once.
    pub fn refresh(&self) -> Option<Arc<Vec<Repo>>> {
        let mut seen = self.seen.lock().expect("settings stamps poisoned");
        let stamps = Stamps::read(&self.home);
        if stamps == seen.stamps {
            return None;
        }
        seen.stamps = stamps;
        let vars = Vars::load(&self.home);
        for key in vars.changed_since(&seen.vars, HOT_KEYS) {
            tracing::warn!(
                "settings: {key} changed in {}; restart mothership to apply it",
                self.home.join(".env").display()
            );
        }
        seen.vars = vars;
        let vars = &seen.vars;
        let models = ModelDefaults::from_vars(vars);
        let mut current = self.models.write().expect("model defaults poisoned");
        if *current != models {
            tracing::info!("settings: model defaults now {models:?}");
            *current = models;
        }
        drop(current);
        let repos = load_repos(vars, &self.home, &self.user_home).and_then(|repos| {
            super::repos::check_gerrit(&repos, self.review, self.gerrit_url.as_deref())?;
            Ok(repos)
        });
        let repos = match repos {
            Ok(repos) => repos,
            Err(e) => {
                tracing::warn!("settings: {e:#}; keeping the current repositories");
                return None;
            }
        };
        let mut current = self.repos.write().expect("repository list poisoned");
        if **current == repos {
            return None;
        }
        *current = Arc::new(repos);
        tracing::info!(
            "settings: repositories reloaded: {}",
            super::repos::names(&current)
        );
        Some(current.clone())
    }
}

/// From `<home>/repos.json`, or the one `REPO_PATH`/`BASE_BRANCH` describe. Never empty.
fn load_repos(vars: &Vars, home: &Path, user_home: &Path) -> Result<Vec<Repo>> {
    Ok(
        match super::repos::load(&home.join("repos.json"), user_home)? {
            Some(repos) => repos,
            None => vec![Repo::single(
                PathBuf::from(vars.require("REPO_PATH")?),
                vars.get("BASE_BRANCH").unwrap_or_else(|| "main".into()),
            )],
        },
    )
}
