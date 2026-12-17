//! Resolving a Gerrit project from a configured clone origin.

/// Literal project names accepted in proxy paths and project-qualified REST calls.
pub fn valid(name: &str) -> bool {
    name.split('/').all(|p| {
        !matches!(p, "" | "." | "..")
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+~".contains(&b))
    })
}

/// A grant for an HTTP clone must match the configured server and context path.
/// SSH origins use Gerrit's own transport port and project namespace.
pub fn for_grant(origin: &str, base: &str) -> Option<String> {
    let url = reqwest::Url::parse(base).ok()?;
    let name = if origin.contains("://") {
        let remote = reqwest::Url::parse(origin).ok()?;
        if !remote.host_str()?.eq_ignore_ascii_case(url.host_str()?)
            || remote.query().is_some()
            || remote.fragment().is_some()
        {
            return None;
        }
        match remote.scheme() {
            "ssh" => remote.path().trim_matches('/').to_string(),
            "http" | "https" if remote.origin() == url.origin() => {
                let path = remote
                    .path()
                    .strip_prefix(url.path().trim_end_matches('/'))?
                    .strip_prefix('/')?;
                path.trim_prefix("a/").trim_end_matches('/').to_string()
            }
            _ => return None,
        }
    } else {
        let (host, path) = split_remote(origin)?;
        if !host.eq_ignore_ascii_case(url.host_str()?) {
            return None;
        }
        path.trim_matches('/').to_string()
    };
    let name = name.trim_suffix(".git");
    valid(name).then(|| name.to_string())
}

/// The project `origin` names when it is on the host of `gerrit_url`: `https://host/a/team/app`,
/// `https://host/team/app.git` and `ssh://user@host:29418/team/app` all name `team/app`. A path
/// `gerrit_url` itself has (`https://host/r`) is left out of the project.
pub fn project_of(origin: &str, gerrit_url: &str) -> Option<String> {
    let (host, path) = split_remote(origin)?;
    let (gerrit_host, base) = split_remote(gerrit_url)?;
    if !host.eq_ignore_ascii_case(gerrit_host) {
        return None;
    }
    let path = path.trim_matches('/');
    let path = match base.trim_matches('/') {
        "" => path,
        base => path
            .strip_prefix(base)
            .and_then(|p| p.strip_prefix('/'))
            .unwrap_or(path),
    };
    // `/a/` is the authenticated HTTP path; the project name never starts with it.
    let path = path.trim_prefix("a/");
    let project = path.trim_suffix(".git");
    (!project.is_empty()).then(|| project.to_string())
}

/// The host and path of a URL (`scheme://user@host:port/path`) or an scp-like remote
/// (`user@host:path`).
fn split_remote(url: &str) -> Option<(&str, &str)> {
    let (authority, path, has_port) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        (authority, path, true)
    } else {
        let (authority, path) = url.split_once(':')?;
        (authority, path, false)
    };
    let host = authority.rsplit('@').next()?;
    let host = if has_port {
        host.split(':').next()?
    } else {
        host
    };
    (!host.is_empty()).then_some((host, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_requires_the_configured_http_server_or_ssh_host() {
        let project = |s| for_grant(s, "https://host/r");
        for origin in [
            "https://bot@host/r/a/team/app",
            "ssh://host:29418/team/app",
            "git@host:team/app.git",
        ] {
            assert_eq!(project(origin).as_deref(), Some("team/app"));
        }
        for origin in [
            "https://host/else/app",
            "https://host/r2/app",
            "https://host:8443/r/app",
            "ssh://else:29418/team/app",
            "https://host/r/%2e%2fapp",
            "file:///r/app",
        ] {
            assert_eq!(project(origin), None, "{origin}");
        }
    }

    #[test]
    fn literal_paths_only() {
        assert!(valid("team/app-1.0"));
        for p in ["", "../app", "app/", "app//x", "x/%2F", "x?q", "x#y"] {
            assert!(!valid(p));
        }
    }

    #[test]
    fn projects_from_origins_on_the_gerrit_host() {
        let gerrit = "https://gerrit.example.com";
        for origin in [
            "https://gerrit.example.com/a/team/app",
            "https://gerrit.example.com/team/app.git",
            "https://acme-bot@Gerrit.Example.com:8443/team/app/",
            "ssh://acme-bot@gerrit.example.com:29418/team/app",
            "acme-bot@gerrit.example.com:team/app.git",
        ] {
            assert_eq!(
                project_of(origin, gerrit).as_deref(),
                Some("team/app"),
                "{origin}"
            );
        }
        for origin in [
            "https://github.com/team/app",
            "git@github.com:team/app.git",
            "https://gerrit.example.com/",
            "/srv/git/app.git",
        ] {
            assert_eq!(project_of(origin, gerrit), None, "{origin}");
        }
        assert_eq!(
            project_of("https://host/r/a/app", "https://host/r/").as_deref(),
            Some("app"),
            "GERRIT_URL's own path"
        );
        assert_eq!(
            project_of("ssh://host:29418/app", "https://host/r").as_deref(),
            Some("app")
        );
    }
}
