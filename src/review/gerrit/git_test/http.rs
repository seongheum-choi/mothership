//! Local HTTP stand-ins for Gerrit and the Linux Claude Bash proxy.

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode, Uri},
};
use std::path::PathBuf;
use std::{io::Write, process::Stdio};

pub(super) async fn authenticated_origin(root: PathBuf) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let root = root.clone();
        async move {
            // `alice:upload-secret` for a push, `acme-bot:secret` for everything else.
            let account = if uri.to_string().ends_with("git-receive-pack") {
                "Basic YWxpY2U6dXBsb2FkLXNlY3JldA=="
            } else {
                "Basic YWNtZS1ib3Q6c2VjcmV0"
            };
            if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some(account) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            let (service, advertise) = match uri.path_and_query().unwrap().as_str() {
                "/a/changes/app~12/revisions/current/review" => {
                    return Ok((
                        [("content-type", "application/json".to_string())],
                        b"{}".to_vec(),
                    ));
                }
                "/a/app/info/refs?service=git-upload-pack" => ("git-upload-pack", true),
                "/a/app/info/refs?service=git-receive-pack" => ("git-receive-pack", true),
                "/a/app/git-upload-pack" => ("git-upload-pack", false),
                "/a/app/git-receive-pack" => ("git-receive-pack", false),
                _ => return Err(StatusCode::NOT_FOUND),
            };
            let mut command = std::process::Command::new(service);
            command.arg("--stateless-rpc");
            let mut data = Vec::new();
            let kind = if advertise {
                command.arg("--advertise-refs");
                let line = format!("# service={service}\n");
                data.extend(format!("{:04x}{line}0000", line.len() + 4).as_bytes());
                "advertisement"
            } else {
                "result"
            };

            let mut child = command
                .arg(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&body).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            data.extend(out.stdout);
            Ok((
                [("content-type", format!("application/x-{service}-{kind}"))],
                data,
            ))
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

/// Simulate Claude Bash's bypass list. A second listener accepts only absolute HTTP proxy
/// requests, records them and hands them to the same gateway as the direct listener.
#[cfg(target_os = "linux")]
pub(super) async fn bash_proxy(
    router: Router,
    env: &mut Vec<(String, String)>,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use axum::{
        extract::Request,
        middleware::{Next, from_fn},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for key in ["no_proxy", "NO_PROXY"] {
        env.push((key.into(), "localhost,127.0.0.1,::1".into()));
    }
    for key in ["http_proxy", "HTTP_PROXY"] {
        env.push((key.into(), url.clone()));
    }
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls = seen.clone();
    let router = router.layer(from_fn(move |req: Request, next: Next| {
        assert_eq!(req.uri().host(), Some("127.0.0.2"));
        calls.lock().unwrap().push(req.uri().path().to_string());
        async move { next.run(req).await }
    }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    seen
}
