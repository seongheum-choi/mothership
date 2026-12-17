//! Loopback gateway for Git smart HTTP, review replies and patch set lookups.

use crate::config::{GerritConfig, git_credentials::Proxy};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, Uri, header},
    response::Response,
};
use std::{sync::Arc, time::Duration};

struct Gateway {
    proxy: Arc<Proxy>,
    cfg: GerritConfig,
    client: reqwest::Client,
}

pub fn start(cfg: &GerritConfig, socket: Option<std::path::PathBuf>) -> Result<Arc<Proxy>> {
    let (proxy, router) = listen(cfg)?;
    if let Some(socket) = socket {
        let listener =
            tokio::net::UnixListener::bind(socket).context("binding the Gerrit bridge")?;
        tokio::spawn(async move { axum::serve(listener, router).await });
    }
    Ok(proxy)
}

pub(super) fn listen(cfg: &GerritConfig) -> Result<(Arc<Proxy>, Router)> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").context("binding loopback")?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let proxy = Proxy::new(
        cfg.url.clone(),
        &cfg.username,
        listener.local_addr()?.port(),
    );
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_hours(1))
        .build()
        .context("building the Gerrit client")?;
    let router = Router::new()
        .fallback(forward)
        .with_state(Arc::new(Gateway {
            proxy: proxy.clone(),
            cfg: cfg.clone(),
            client,
        }));
    let tcp = router.clone();
    tokio::spawn(async move { axum::serve(listener, tcp).await });
    Ok((proxy, router))
}

async fn forward(State(g): State<Arc<Gateway>>, request: Request) -> Result<Response, StatusCode> {
    let (parts, body) = request.into_parts();
    let given = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    let git = parts.uri.path().starts_with("/git/");
    let fetch = git
        && (parts.uri.query() == Some("service=git-upload-pack")
            || parts.uri.path().ends_with("/git-upload-pack"));
    if !g.proxy.admits(given, fetch) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let path = target(&parts.method, &parts.uri).ok_or(StatusCode::FORBIDDEN)?;
    let mut upstream = g
        .client
        .request(parts.method.clone(), format!("{}/a/{path}", g.cfg.url))
        .basic_auth(&g.cfg.username, Some(&g.cfg.http_password));
    if git {
        for name in ["git-protocol", "content-type", "content-encoding"] {
            if let Some(value) = parts.headers.get(name) {
                upstream = upstream.header(name, value);
            }
        }
        if parts.method == Method::POST {
            // Git streams packs larger than http.postBuffer using chunked transfer.
            upstream = upstream.body(reqwest::Body::wrap_stream(body.into_data_stream()));
        }
    } else if parts.method == Method::POST {
        let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        upstream = upstream.json(&reply(&bytes).ok_or(StatusCode::BAD_REQUEST)?);
    }
    let response = upstream.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    if !response.status().is_success() {
        return Err(if response.status().is_redirection() {
            StatusCode::BAD_GATEWAY
        } else {
            response.status()
        });
    }
    let mut out = Response::builder().status(response.status());
    if let Some(value) = response.headers().get(header::CONTENT_TYPE) {
        out = out.header(header::CONTENT_TYPE, value);
    }
    out.body(Body::from_stream(response.bytes_stream()))
        .map_err(|_| StatusCode::BAD_GATEWAY)
}

/// Re-encode only replies. A raw `ReviewInput` could cast votes or act on another user's behalf.
fn reply(bytes: &[u8]) -> Option<serde_json::Value> {
    let review: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let fields = review.as_object()?;
    if review["tag"] != super::reply::TAG
        || fields.len() != 2
        || !(review["message"].is_string() || review["comments"].is_object())
    {
        return None;
    }
    Some(review)
}

/// Construct only known Gerrit operations. Never accept a destination, arbitrary REST query,
/// encoded path separator or dot segment from the caller.
fn target(method: &Method, uri: &Uri) -> Option<String> {
    let path = uri.path();
    let sha = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if uri.query().is_none() {
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["", "commit", id] if method == Method::GET && sha(id) => {
                return Some(format!("changes/?q=commit:{id}+-is:abandoned"));
            }
            ["", "review", change, revision]
                if method == Method::POST
                    && number(change)
                    && (*revision == "current" || number(revision) || sha(revision)) =>
            {
                return Some(format!("changes/{change}/revisions/{revision}/review"));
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
    let safe = |p: &str| {
        !matches!(p, "" | "." | "..")
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+~".contains(&b))
    };
    name.split('/')
        .all(safe)
        .then(|| format!("{name}/{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tagged_replies_are_forwarded() {
        assert!(reply(br#"{"tag":"mothership","message":"ok"}"#).is_some());
        assert!(reply(br#"{"message":"ok"}"#).is_none());
        assert!(
            reply(br#"{"tag":"mothership","message":"ok","labels":{"Code-Review":2}}"#).is_none()
        );
        assert!(reply(br#"{"tag":"mothership","on_behalf_of":1}"#).is_none());
    }

    #[test]
    fn only_known_operations_on_literal_paths() {
        let get = |uri: &str| target(&Method::GET, &uri.parse().unwrap());
        let post = |uri: &str| target(&Method::POST, &uri.parse().unwrap());
        assert_eq!(
            get("/git/a/team/app/info/refs?service=git-upload-pack").unwrap(),
            "team/app/info/refs?service=git-upload-pack"
        );
        assert_eq!(
            post("/git/team/app.git/git-receive-pack").unwrap(),
            "team/app.git/git-receive-pack"
        );
        assert_eq!(
            post("/review/1/current").unwrap(),
            "changes/1/revisions/current/review"
        );
        assert!(get(&format!("/commit/{}", "a".repeat(40))).is_some());
        for path in [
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
