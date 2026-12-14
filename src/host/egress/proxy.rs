//! The proxy's protocol: HTTP `CONNECT` for TLS and absolute `http://` requests for plain HTTP,
//! each to a host `allowed-domains` names, answered with an error that says why otherwise.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};

/// The most a request's head may take before it is refused.
const HEAD_CAP: usize = 64 * 1024;
/// How long a client may take to send its request's head, and a host to accept the connection.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Headers for the proxy, or for a connection the client would keep open for other hosts' requests.
const HOP: [&str; 4] = [
    "connection",
    "proxy-connection",
    "proxy-authorization",
    "keep-alive",
];

/// Serves connections to a new localhost port, which it returns.
pub(super) fn listen_tcp(state: PathBuf) -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let listener = tokio::net::TcpListener::from_std(listener)?;
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, _)) => drop(tokio::spawn(serve(client, state.clone()))),
                Err(e) => pause(&e).await,
            }
        }
    });
    Ok(port)
}

/// Serves connections to the Unix socket `socket`, made anew.
pub(super) fn listen_unix(socket: &Path, state: PathBuf) -> std::io::Result<()> {
    crate::store::remove_if_present(socket)?;
    let listener = std::os::unix::net::UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::UnixListener::from_std(listener)?;
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, _)) => drop(tokio::spawn(serve(client, state.clone()))),
                Err(e) => pause(&e).await,
            }
        }
    });
    Ok(())
}

/// After a failed accept, such as one out of file descriptors, so it is not retried at once.
async fn pause(e: &std::io::Error) {
    tracing::warn!("egress proxy: cannot accept a connection: {e}");
    tokio::time::sleep(Duration::from_secs(1)).await;
}

/// One client connection: its request, refused or passed on to the host it names, then bytes
/// both ways until either side closes.
async fn serve(mut client: impl AsyncRead + AsyncWrite + Unpin, state: PathBuf) {
    let Ok(Ok((head, early))) = tokio::time::timeout(TIMEOUT, read_head(&mut client)).await else {
        return;
    };
    let request = match parse(&head) {
        Ok(request) => request,
        Err(why) => return answer(&mut client, "400 Bad Request", why).await,
    };
    let host = &request.host;
    if !allowed(&state, host) {
        tracing::info!("egress proxy refused {host}");
        let why = format!(
            "{host} is not on the allow list: mothership's egress proxy lets runs reach only the \
             hosts in allowed-domains"
        );
        return answer(&mut client, "403 Host Not On The Allow List", &why).await;
    }
    let connected =
        tokio::time::timeout(TIMEOUT, TcpStream::connect((host.as_str(), request.port))).await;
    let mut upstream = match connected {
        Ok(Ok(upstream)) => upstream,
        Ok(Err(e)) => {
            let why = format!("cannot reach {host}:{}: {e}", request.port);
            return answer(&mut client, "502 Bad Gateway", &why).await;
        }
        Err(_) => {
            let why = format!("{host}:{} did not answer", request.port);
            return answer(&mut client, "504 Gateway Timeout", &why).await;
        }
    };
    let sent = match &request.forward {
        None => {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
        }
        Some(head) => upstream.write_all(head.as_bytes()).await,
    };
    if sent.is_ok() && upstream.write_all(&early).await.is_ok() {
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    }
}

/// The request's head before its blank line, and whatever the client sent after it.
async fn read_head(client: &mut (impl AsyncRead + Unpin)) -> std::io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let early = buf.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&buf[..end]).into_owned(), early));
        }
        if buf.len() > HEAD_CAP {
            return Err(std::io::Error::other("request head too long"));
        }
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn answer(client: &mut (impl AsyncWrite + Unpin), status: &str, why: &str) {
    let text = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{why}\n",
        why.len() + 1
    );
    let _ = client.write_all(text.as_bytes()).await;
    let _ = client.shutdown().await;
}

/// Whether `allowed-domains` under `state` lets a run reach `host`: every host without the file,
/// as a run is restricted only while it is there.
fn allowed(state: &Path, host: &str) -> bool {
    crate::config::sandbox::allowed_hosts(state)
        .is_none_or(|list| list.iter().any(|pattern| matches(pattern, host)))
}

/// `pattern` as Claude Code's sandbox reads it: a host itself, or `*.` and a domain for any host
/// under that domain but not the domain itself.
fn matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(domain) => host
            .strip_suffix(domain)
            .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => host == pattern,
    }
}

/// Where a request goes, and for plain HTTP the head to send there.
#[derive(Debug, PartialEq)]
struct Request {
    host: String,
    port: u16,
    /// `None` for `CONNECT`, whose client speaks to the host itself once connected.
    forward: Option<String>,
}

fn parse(head: &str) -> Result<Request, &'static str> {
    let mut lines = head.split("\r\n");
    let line: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let [method, target, version] = line[..] else {
        return Err("not an HTTP request");
    };
    if method == "CONNECT" {
        let (host, port) = authority(target, None)?;
        return Ok(Request {
            host,
            port,
            forward: None,
        });
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or("only CONNECT and http:// requests go through this proxy")?;
    let (at, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let (host, port) = authority(at, Some(80))?;
    let slash = if path.starts_with('/') { "" } else { "/" };
    let mut forward = format!("{method} {slash}{path} {version}\r\n");
    for line in lines {
        let name = line.split(':').next().unwrap_or_default();
        if !HOP.contains(&name.trim().to_ascii_lowercase().as_str()) {
            forward.push_str(line);
            forward.push_str("\r\n");
        }
    }
    // One request per connection, so a client cannot send the next to another host through it.
    forward.push_str("Connection: close\r\n\r\n");
    Ok(Request {
        host,
        port,
        forward: Some(forward),
    })
}

/// `host[:port]` or `[v6]:port`, lowercased, with `default` for a missing port.
fn authority(at: &str, default: Option<u16>) -> Result<(String, u16), &'static str> {
    let (host, port) = match at.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => {
            (host, Some(port.parse().map_err(|_| "not a port")?))
        }
        _ => (at, None),
    };
    let port = port.or(default).ok_or("no port")?;
    let host = (host.strip_prefix('['))
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':');
    if host.is_empty() || !host.chars().all(valid) {
        return Err("not a host name");
    }
    Ok((host.to_ascii_lowercase(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_hosts_and_subdomains() {
        assert!(matches("github.com", "github.com"));
        assert!(!matches("github.com", "api.github.com"));
        assert!(matches("*.npmjs.org", "registry.npmjs.org"));
        assert!(matches("*.NPMjs.org", "a.b.npmjs.org"));
        assert!(!matches("*.npmjs.org", "npmjs.org"));
        assert!(!matches("*.npmjs.org", "evilnpmjs.org"));
    }

    #[test]
    fn reads_where_a_request_goes() {
        let connect = parse("CONNECT API.github.com:443 HTTP/1.1\r\nHost: x").unwrap();
        assert_eq!(
            connect,
            Request {
                host: "api.github.com".into(),
                port: 443,
                forward: None
            }
        );
        let v6 = parse("CONNECT [::1]:8443 HTTP/1.1").unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("::1", 8443));

        let get = parse(
            "GET http://example.com:8080?q=1 HTTP/1.1\r\nHost: example.com\r\n\
             Proxy-Connection: keep-alive\r\nConnection: keep-alive\r\nAccept: */*",
        )
        .unwrap();
        assert_eq!((get.host.as_str(), get.port), ("example.com", 8080));
        assert_eq!(
            get.forward.unwrap(),
            "GET /?q=1 HTTP/1.1\r\nHost: example.com\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
        let plain = parse("GET http://example.com/a/b HTTP/1.0").unwrap();
        assert_eq!(plain.port, 80);
        assert!(plain.forward.unwrap().starts_with("GET /a/b HTTP/1.0\r\n"));

        for bad in [
            "CONNECT github.com HTTP/1.1",
            "CONNECT github.com:x HTTP/1.1",
            "CONNECT a\u{7f}b:443 HTTP/1.1",
            "GET https://github.com/ HTTP/1.1",
            "GET http://user@github.com/ HTTP/1.1",
            "GET /",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn refuses_a_host_off_the_list_and_passes_one_on_it() {
        let state = std::env::temp_dir().join(format!("mothership-egress-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("allowed-domains"), "localhost\n").unwrap();
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = target.accept().await.unwrap();
            s.write_all(b"hello").await.unwrap();
        });
        let port = listen_tcp(state.clone()).unwrap();
        let ask = |request: String| async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(request.as_bytes()).await.unwrap();
            let mut out = Vec::new();
            let _ = s.read_to_end(&mut out).await;
            String::from_utf8_lossy(&out).into_owned()
        };
        let refused = ask("CONNECT example.com:443 HTTP/1.1\r\n\r\n".into()).await;
        assert!(refused.starts_with("HTTP/1.1 403 "), "{refused}");
        assert!(
            refused.contains("example.com is not on the allow list"),
            "{refused}"
        );
        let passed = ask(format!("CONNECT localhost:{target_port} HTTP/1.1\r\n\r\n")).await;
        assert_eq!(passed, "HTTP/1.1 200 Connection Established\r\n\r\nhello");
        std::fs::remove_dir_all(&state).unwrap();
    }
}
