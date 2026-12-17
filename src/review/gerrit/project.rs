//! Which of this instance's git repositories a Gerrit project is: those whose `origin` is that
//! project on the host in `GERRIT_URL`.

use crate::config::gerrit_project::project_of;
use crate::config::repos::{Repo, origin_url};

/// Repository names (as in `repos.json`) and their Gerrit projects, replaced whole when the
/// repository list is reloaded.
#[derive(Debug, Default)]
pub(super) struct Projects(Vec<(String, String)>);

impl Projects {
    /// The git repositories in `repos` whose origin is on the host of `gerrit_url`.
    pub(super) fn resolve(repos: &[Repo], gerrit_url: &str) -> Self {
        let mut projects = Vec::new();
        for repo in repos.iter().filter(|r| r.git) {
            match origin_url(&repo.path) {
                Ok(url) => {
                    if let Some(project) = project_of(&url, gerrit_url) {
                        projects.push((repo.name.clone(), project));
                    }
                }
                Err(e) => tracing::warn!("gerrit feedback off for repo {}: {e:#}", repo.name),
            }
        }
        Self(projects)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn list(&self) -> String {
        let projects: Vec<&str> = self.0.iter().map(|(_, p)| p.as_str()).collect();
        projects.join(", ")
    }

    /// Names of the repositories whose origin is `project`; usually one.
    pub(super) fn names(&self, project: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(_, p)| p == project)
            .map(|(name, _)| name.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_names_by_project() {
        let projects = Projects(vec![
            ("app".into(), "team/app".into()),
            ("app-v2".into(), "team/app".into()),
            ("lib".into(), "team/lib".into()),
        ]);
        assert_eq!(projects.names("team/app"), ["app", "app-v2"]);
        assert!(
            projects.names("Team/App").is_empty(),
            "project names keep case"
        );
        assert_eq!(projects.list(), "team/app, team/app, team/lib");
    }
}
