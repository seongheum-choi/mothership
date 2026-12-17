//! Real smart HTTP fetch and push through the Gerrit gateway.

use crate::worktree::ensure;
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode, Uri},
};
use std::path::{Path, PathBuf};
use std::{io::Write, process::Stdio};

async fn authenticated_origin(root: PathBuf) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let root = root.clone();
        async move {
            if headers.get("authorization").and_then(|h| h.to_str().ok())
                != Some("Basic YWNtZS1ib3Q6c2VjcmV0")
            {
                return Err(StatusCode::UNAUTHORIZED);
            }
            let (service, advertise) = match uri.path_and_query().unwrap().as_str() {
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

fn run(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn service_fetch_and_agent_push_sign_in_via_the_proxy() {
    let tmp = std::env::temp_dir().join(format!("mothership-fetch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("temp dir");
    let (src, origin, clone) = (tmp.join("src"), tmp.join("origin.git"), tmp.join("clone"));
    run(&tmp, &["init", "-q", "-b", "main", "src"]);
    run(&src, &["commit", "-q", "--allow-empty", "-m", "first"]);
    run(&tmp, &["clone", "-q", "--bare", "src", "origin.git"]);
    run(&tmp, &["clone", "-q", "origin.git", "clone"]);
    let url = authenticated_origin(origin.clone()).await;
    run(
        &clone,
        &["remote", "set-url", "origin", &format!("{url}/a/app")],
    );
    run(&src, &["commit", "-q", "--allow-empty", "-m", "second"]);
    run(
        &src,
        &["push", "-q", origin.to_str().expect("utf-8"), "main"],
    );

    let second = run(&src, &["rev-parse", "HEAD"]);

    // No global helper, no prompt, no proxy for the loopback origin.
    let base: Vec<(String, String)> = [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", ""),
        ("SSH_ASKPASS", ""),
        ("no_proxy", "*"),
        ("NO_PROXY", "*"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
    .collect();
    let stale = ensure(&clone, &tmp.join("A-1"), "a-1", "main", &base)
        .await
        .expect("cut from local refs");
    assert_ne!(
        run(&stale, &["rev-parse", "HEAD"]),
        second,
        "no credentials"
    );

    let gerrit = crate::config::GerritConfig {
        url: url.clone(),
        username: "acme-bot".into(),
        http_password: "secret".into(),
        webhook_token: None,
        trusted_emails: Vec::new(),
        mention: "acme-bot".into(),
    };
    let mut env = base.clone();
    let (proxy, _) = super::proxy::listen(&gerrit).unwrap();
    env.extend(proxy.git_env());
    let fresh = ensure(&clone, &tmp.join("A-2"), "a-2", "main", &env)
        .await
        .expect("cut from origin");
    assert_eq!(run(&fresh, &["rev-parse", "HEAD"]), second);
    let config = std::fs::read_to_string(clone.join(".git/config")).expect("config");
    assert!(!config.contains("secret"), "{config}");
    run(&fresh, &["commit", "-q", "--allow-empty", "-m", "review"]);
    // Gerrit also offers clone URLs containing the account name.
    let named = url.replace("http://", "http://acme-bot@");
    run(
        &fresh,
        &["remote", "set-url", "origin", &format!("{named}/a/app")],
    );
    let mut agent = base;
    let _grant = proxy.grant(&mut agent);
    let pushed = tokio::process::Command::new("git")
        .current_dir(&fresh)
        .envs(agent)
        .args(["push", "origin", "HEAD:refs/for/main%topic=A-2"])
        .output()
        .await
        .unwrap();
    assert!(pushed.status.success(), "{pushed:?}");
    assert_eq!(
        run(&origin, &["rev-parse", "refs/for/main%topic=A-2"]),
        run(&fresh, &["rev-parse", "HEAD"])
    );
    let _ = std::fs::remove_dir_all(&tmp);
}
