//! The proxy's connections: at most [`MAX_CONNECTIONS`] at once, each a request to a host
//! `allowed-domains` names at an address it may reach, answered with an error that says why
//! otherwise, then relayed until it closes or idles.

use super::{allow, relay::relay, request::parse};
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore},
};

/// How many connections the proxy holds open at once, for every run together, so no run can
/// take all of mothership's file descriptors; one past it is closed at once.
pub(super) const MAX_CONNECTIONS: usize = 256;
/// The most a request's head may take before it is refused.
const HEAD_CAP: usize = 64 * 1024;
/// How long a client may take to send its request's head, and a host to resolve and accept.
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection may stay open with neither side sending anything.
const IDLE: Duration = Duration::from_mins(5);

/// Serves connections to a new localhost port, which it returns.
pub(super) fn listen_tcp(state: PathBuf, cap: usize) -> io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let gate = Gate::new(state, cap);
    tokio::spawn(async move {
        loop {
            gate.take(listener.accept().await.map(|(c, _)| c)).await;
        }
    });
    Ok(port)
}

/// Serves connections to the Unix socket `socket`, made anew.
pub(super) fn listen_unix(socket: &Path, state: PathBuf, cap: usize) -> io::Result<()> {
    crate::store::remove_if_present(socket)?;
    let listener = std::os::unix::net::UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::UnixListener::from_std(listener)?;
    let gate = Gate::new(state, cap);
    tokio::spawn(async move {
        loop {
            gate.take(listener.accept().await.map(|(c, _)| c)).await;
        }
    });
    Ok(())
}

/// What every accepted connection passes: a free slot.
struct Gate {
    state: PathBuf,
    cap: usize,
    slots: Arc<Semaphore>,
    /// Whether the last connection found no slot, so a run hammering the proxy is logged once.
    full: AtomicBool,
}

impl Gate {
    fn new(state: PathBuf, cap: usize) -> Self {
        Self {
            state,
            cap,
            slots: Arc::new(Semaphore::new(cap)),
            full: AtomicBool::new(false),
        }
    }

    async fn take<S>(&self, accepted: io::Result<S>)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let client = match accepted {
            Ok(client) => client,
            Err(e) => {
                // Such as one out of file descriptors, so it is not retried at once.
                tracing::warn!("egress proxy: cannot accept a connection: {e}");
                return tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        match Arc::clone(&self.slots).try_acquire_owned() {
            Ok(slot) => {
                self.full.store(false, Ordering::Relaxed);
                drop(tokio::spawn(serve(client, self.state.clone(), slot)));
            }
            Err(_) if !self.full.swap(true, Ordering::Relaxed) => tracing::warn!(
                "egress proxy: all {} connections are in use, closing new ones until one ends",
                self.cap
            ),
            Err(_) => {}
        }
    }
}

/// One client connection, holding `_slot` until it ends: its request, refused or passed on to
/// the host it names, then bytes both ways until either side closes or idles.
async fn serve(
    mut client: impl AsyncRead + AsyncWrite + Unpin,
    state: PathBuf,
    _slot: OwnedSemaphorePermit,
) {
    let Ok(Ok((head, early))) = tokio::time::timeout(TIMEOUT, read_head(&mut client)).await else {
        return;
    };
    let request = match parse(&head) {
        Ok(request) => request,
        Err(why) => return answer(&mut client, "400 Bad Request", why).await,
    };
    let (host, port) = (&request.host, request.port);
    let Some(internal) = allow::allowed(&state, host) else {
        tracing::info!("egress proxy refused {host}");
        let why = format!(
            "{host} is not on the allow list: mothership's egress proxy lets runs reach only the \
             hosts in allowed-domains"
        );
        return answer(&mut client, "403 Host Not On The Allow List", &why).await;
    };
    let mut upstream = match tokio::time::timeout(TIMEOUT, connect(host, port, internal)).await {
        Ok(Ok(upstream)) => upstream,
        Ok(Err((status, why))) => return answer(&mut client, status, &why).await,
        Err(_) => {
            let why = format!("{host}:{port} did not answer");
            return answer(&mut client, "504 Gateway Timeout", &why).await;
        }
    };
    // Within `TIMEOUT`, so a peer that never reads cannot hold a slot before the idle timer runs.
    let sent = tokio::time::timeout(TIMEOUT, async {
        match &request.forward {
            None => {
                client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await?;
            }
            Some(head) => upstream.write_all(head.as_bytes()).await?,
        }
        upstream.write_all(&early).await
    })
    .await;
    if let Ok(Ok(())) = sent {
        relay(client, upstream, IDLE).await;
    }
}

/// A connection to `host`, at one of the addresses it resolves to that [`allow::reachable`]
/// keeps, or the status and reason to answer the client with.
async fn connect(
    host: &str,
    port: u16,
    internal: bool,
) -> Result<TcpStream, (&'static str, String)> {
    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| ("502 Bad Gateway", format!("cannot resolve {host}: {e}")))?
        .collect();
    let addrs = allow::reachable(resolved, internal);
    if addrs.is_empty() {
        tracing::info!("egress proxy refused {host}, which resolves to an internal address");
        let why = format!(
            "{host} resolves to a loopback, link-local or private address, which mothership's \
             egress proxy lets runs reach only when allowed-domains names it by its address or \
             as localhost"
        );
        return Err(("403 Internal Address", why));
    }
    // The checked addresses themselves, so a second lookup cannot answer differently.
    TcpStream::connect(&addrs[..]).await.map_err(|e| {
        (
            "502 Bad Gateway",
            format!("cannot reach {host}:{port}: {e}"),
        )
    })
}

/// The request's head before its blank line, and whatever the client sent after it.
async fn read_head(client: &mut (impl AsyncRead + Unpin)) -> io::Result<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let early = buf.split_off(end + 4);
            return Ok((String::from_utf8_lossy(&buf[..end]).into_owned(), early));
        }
        if buf.len() > HEAD_CAP {
            return Err(io::Error::other("request head too long"));
        }
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(name: &str, list: &str) -> PathBuf {
        let state = std::env::temp_dir().join(format!("mothership-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("allowed-domains"), list).unwrap();
        state
    }

    async fn ask(port: u16, request: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn refuses_a_host_off_the_list_and_passes_one_on_it() {
        let state = state_with("egress", "localhost\n");
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = target.accept().await.unwrap();
            s.write_all(b"hello").await.unwrap();
        });
        let port = listen_tcp(state.clone(), MAX_CONNECTIONS).unwrap();
        let refused = ask(port, "CONNECT example.com:443 HTTP/1.1\r\n\r\n").await;
        assert!(refused.starts_with("HTTP/1.1 403 "), "{refused}");
        assert!(
            refused.contains("example.com is not on the allow list"),
            "{refused}"
        );
        let request = format!("CONNECT localhost:{target_port} HTTP/1.1\r\n\r\n");
        let passed = ask(port, &request).await;
        assert_eq!(passed, "HTTP/1.1 200 Connection Established\r\n\r\nhello");
        std::fs::remove_dir_all(&state).unwrap();
    }

    #[tokio::test]
    async fn closes_connections_past_the_cap_until_one_ends() {
        let state = state_with("egress-cap", "");
        let port = listen_tcp(state.clone(), 2).unwrap();
        let idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let _idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut over = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let mut got = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(5), over.read_to_end(&mut got)).await;
        assert!(closed.is_ok() && got.is_empty(), "{closed:?} {got:?}");

        drop(idle);
        let refused = "CONNECT example.com:443 HTTP/1.1\r\n\r\n";
        let mut answer = String::new();
        for _ in 0..50 {
            answer = ask(port, refused).await;
            if !answer.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        std::fs::remove_dir_all(&state).unwrap();
    }
}
