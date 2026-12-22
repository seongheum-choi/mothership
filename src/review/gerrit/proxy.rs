//! Loopback gateway for Git smart HTTP, review replies and patch set lookups.

use crate::config::{
    GerritConfig,
    git_credentials::{LOOPBACK, Proxy},
};
use anyhow::{Context, Result};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, header},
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
    let listener = std::net::TcpListener::bind((LOOPBACK, 0)).context("binding loopback")?;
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
    let scope = g.proxy.scope(given).ok_or(StatusCode::UNAUTHORIZED)?;
    let path =
        super::target::path(&scope, &parts.method, &parts.uri).ok_or(StatusCode::FORBIDDEN)?;
    let receive = git && path.ends_with("/git-receive-pack");
    // Covers the ref advertisement a push starts with, whose account Gerrit checks too.
    let (username, password) = match &g.cfg.uploader {
        Some(login) if git && path.ends_with("git-receive-pack") => {
            (&login.username, &login.http_password)
        }
        _ => (&g.cfg.username, &g.cfg.http_password),
    };
    let mut upstream = g
        .client
        .request(parts.method.clone(), format!("{}/a/{path}", g.cfg.url))
        .basic_auth(username, Some(password));
    if git {
        for name in ["git-protocol", "content-type", "content-encoding"] {
            if let Some(value) = parts.headers.get(name) {
                upstream = upstream.header(name, value);
            }
        }
        if parts.method == Method::POST {
            // Git streams packs larger than http.postBuffer using chunked transfer.
            let stream = if receive {
                if parts.headers.contains_key(header::CONTENT_ENCODING) {
                    return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
                }
                match super::receive::checked(body).await {
                    Ok(stream) => stream,
                    Err(response) => return Ok(*response),
                }
            } else {
                reqwest::Body::wrap_stream(body.into_data_stream())
            };
            upstream = upstream.body(stream);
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
}
