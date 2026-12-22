//! Real smart HTTP fetch and push through the Gerrit gateway.

use crate::worktree::ensure;
use std::path::Path;

mod http;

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
    run(&origin, &["config", "receive.advertisePushOptions", "true"]);
    run(&tmp, &["clone", "-q", "origin.git", "clone"]);
    let url = http::authenticated_origin(origin.clone()).await;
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
        uploader: Some(crate::config::GerritLogin {
            username: "alice".into(),
            http_password: "upload-secret".into(),
        }),
        webhook_token: None,
        poll_interval: std::time::Duration::from_secs(60),
        trusted_emails: Vec::new(),
        mention: "acme-bot".into(),
    };
    let mut env = base.clone();
    let (proxy, router) = super::proxy::listen(&gerrit).unwrap();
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
    let _grant = proxy.grant(&mut agent, &format!("{url}/a/app")).unwrap();
    #[cfg(target_os = "linux")]
    let seen = http::bash_proxy(router, &mut agent).await;
    #[cfg(not(target_os = "linux"))]
    drop(router);
    check_pushes(&fresh, &agent).await;
    #[cfg(target_os = "linux")]
    check_bash(&tmp, agent, &seen).await;
    assert_eq!(
        run(&origin, &["rev-parse", "refs/for/main%topic=A-2"]),
        run(&fresh, &["rev-parse", "HEAD"])
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

async fn check_pushes(dir: &Path, env: &[(String, String)]) {
    for option in ["submit", "l=Code-Review+2", "topic=A-2"] {
        push(
            dir,
            env,
            &["-o", option, "origin", "HEAD:refs/for/main"],
            Some("git push -o is disabled"),
        )
        .await;
    }
    for magic in ["l=Code-Review+2,submit", "merged", "topic=x,notify=ALL"] {
        push(
            dir,
            env,
            &["origin", &format!("HEAD:refs/for/main%{magic}")],
            Some("only topic"),
        )
        .await;
    }
    push(dir, env, &["origin", "HEAD:refs/for/main%topic=A-2"], None).await;
    for target in [
        ":refs/for/main%topic=A-2",
        "HEAD:refs/heads/other",
        "HEAD:refs/meta/config",
    ] {
        push(dir, env, &["origin", target], Some("403")).await;
    }
}

async fn push(dir: &Path, env: &[(String, String)], args: &[&str], error: Option<&str>) {
    let out = tokio::process::Command::new("git")
        .current_dir(dir)
        .envs(env.iter().cloned())
        .arg("push")
        .args(args)
        .output()
        .await
        .unwrap();
    assert_eq!(out.status.success(), error.is_none(), "{out:?}");
    if let Some(reason) = error {
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
    }
}

#[cfg(target_os = "linux")]
async fn check_bash(
    tmp: &Path,
    agent: Vec<(String, String)>,
    seen: &std::sync::Mutex<Vec<String>>,
) {
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("/git-receive-pack"))
    );
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_ok()
    {
        let bin = super::reply::install(tmp).unwrap();
        let out = tokio::process::Command::new("bash")
            .args(["-c", r#"echo done | "$1/gerrit-reply" 12 current"#, "test"])
            .arg(bin)
            .envs(agent)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(
            seen.lock()
                .unwrap()
                .contains(&"/review/12/current".to_string())
        );
    }
}
