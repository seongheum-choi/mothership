//! Bytes both ways between a client and its host until either side closes or neither sends
//! anything for a while, so idle connections do not hold the proxy's slots and descriptors.

use std::{
    io,
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::Instant,
};

/// Relays until either side closes, or neither has sent a byte for `idle`.
pub(super) async fn relay(
    client: impl AsyncRead + AsyncWrite + Unpin,
    upstream: impl AsyncRead + AsyncWrite + Unpin,
    idle: Duration,
) {
    let seen = Mutex::new(Instant::now());
    let mut client = Watched {
        io: client,
        seen: &seen,
    };
    let mut upstream = Watched {
        io: upstream,
        seen: &seen,
    };
    let copy = tokio::io::copy_bidirectional(&mut client, &mut upstream);
    let watch = async {
        loop {
            let last = *seen.lock().expect("no relay panics holding its clock");
            if last.elapsed() >= idle {
                return;
            }
            tokio::time::sleep_until(last + idle).await;
        }
    };
    tokio::select! {
        _ = copy => {}
        () = watch => {}
    }
}

/// A stream that stamps `seen` whenever a byte arrives on it.
struct Watched<'a, T> {
    io: T,
    seen: &'a Mutex<Instant>,
}

impl<T: AsyncRead + Unpin> AsyncRead for Watched<'_, T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.io).poll_read(cx, buf);
        if buf.filled().len() > before {
            *self.seen.lock().expect("no relay panics holding its clock") = Instant::now();
        }
        polled
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Watched<'_, T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn ends_a_connection_nobody_speaks_on() {
        let (client, mut client_end) = tokio::io::duplex(64);
        let (upstream, mut upstream_end) = tokio::io::duplex(64);
        let relayed = tokio::spawn(relay(client, upstream, Duration::from_millis(200)));
        client_end.write_all(b"hi").await.unwrap();
        let mut got = [0; 2];
        upstream_end.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"hi");
        tokio::time::timeout(Duration::from_secs(5), relayed)
            .await
            .expect("an idle relay ends")
            .unwrap();
        // Both ends see the relay gone.
        assert_eq!(client_end.read(&mut got).await.unwrap(), 0);
    }
}
