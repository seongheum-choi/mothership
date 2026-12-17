//! Only project-scoped Gerrit operations, plus fetches for the service.
use crate::config::git_credentials::Scope;
use axum::http::{Method, Uri};

/// Construct only known Gerrit operations. Never accept a destination, arbitrary REST query,
/// encoded path separator or dot segment from the caller.
pub(super) fn path(scope: &Scope, method: &Method, uri: &Uri) -> Option<String> {
    let path = uri.path();
    let sha = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Scope::Project(project) = scope
        && uri.query().is_none()
    {
        let encoded = project
            .replace('/', "%2F")
            .replace('+', "%2B")
            .replace('~', "%7E");
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["", "commit", id] if method == Method::GET && sha(id) => {
                return Some(format!(
                    "changes/?q=project:{encoded}+commit:{id}+-is:abandoned"
                ));
            }
            ["", "review", change, revision]
                if method == Method::POST
                    && number(change)
                    && (*revision == "current" || number(revision) || sha(revision)) =>
            {
                return Some(format!(
                    "changes/{encoded}~{change}/revisions/{revision}/review"
                ));
            }
            _ => {}
        }
    }
    let project = path.strip_prefix("/git/")?;
    let project = project.strip_prefix("a/").unwrap_or(project);
    let (name, suffix) = match (method, uri.query()) {
        (&Method::GET, Some(q @ ("service=git-upload-pack" | "service=git-receive-pack"))) => (
            project.strip_suffix("/info/refs")?,
            format!("info/refs?{q}"),
        ),
        (&Method::POST, None) => {
            let (name, op @ ("git-upload-pack" | "git-receive-pack")) = project.rsplit_once('/')?
            else {
                return None;
            };
            (name, op.to_string())
        }
        _ => return None,
    };
    let project = name.strip_suffix(".git").unwrap_or(name);
    match scope {
        Scope::Fetch if !suffix.ends_with("git-upload-pack") => None,
        Scope::Project(allowed) if allowed != project => None,
        _ if crate::config::gerrit_project::valid(project) => Some(format!("{project}/{suffix}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_may_only_fetch() {
        let post = |uri: &str| path(&Scope::Fetch, &Method::POST, &uri.parse().unwrap());
        assert!(post("/git/team/app/git-upload-pack").is_some());
        assert!(post("/git/team/app/git-receive-pack").is_none());
        assert!(post("/review/1/current").is_none());
        assert!(
            path(
                &Scope::Fetch,
                &Method::GET,
                &"/git/app/info/refs?service=git-receive-pack"
                    .parse()
                    .unwrap()
            )
            .is_none()
        );
    }

    #[test]
    fn only_known_operations_on_literal_paths() {
        let scope = Scope::Project("team/app".into());
        let get = |uri: &str| path(&scope, &Method::GET, &uri.parse().unwrap());
        let post = |uri: &str| path(&scope, &Method::POST, &uri.parse().unwrap());
        assert_eq!(
            get("/git/a/team/app/info/refs?service=git-upload-pack").unwrap(),
            "team/app/info/refs?service=git-upload-pack"
        );
        assert_eq!(
            post("/git/team/app.git/git-receive-pack").unwrap(),
            "team/app/git-receive-pack"
        );
        assert_eq!(
            post("/review/1/current").unwrap(),
            "changes/team%2Fapp~1/revisions/current/review"
        );
        assert!(get(&format!("/commit/{}", "a".repeat(40))).is_some());
        for path in [
            "/git/team/other/git-receive-pack",
            "/git/team/other/info/refs?service=git-upload-pack",
            "/git/team/other/git-upload-pack",
            "/review/1/current?x",
            "/review/../1",
            "/commit/x",
            "/git/a/../git-upload-pack",
            "/git/%2e%2e/git-upload-pack",
            "/git/a//git-receive-pack",
            "/git/app/info/refs?service=git-upload-pack&x",
            "/a/accounts/self/password.http",
        ] {
            assert!(get(path).is_none() && post(path).is_none(), "{path}");
        }
    }
}
