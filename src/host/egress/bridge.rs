//! The bridge a restricted Linux run's outer bubblewrap starts in the run's network namespace:
//! it listens on the namespace's loopback, hands each connection on to the proxy's Unix socket,
//! which its mounts still reach, and runs the confined command beside it.

use crate::config::git_credentials::LOOPBACK;
use std::{
    io,
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    os::unix::{net::UnixStream, process::ExitStatusExt},
    path::Path,
    process::{Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// How many connections the bridge relays at once, two threads each; one past it is closed.
const MAX_CONNECTIONS: usize = 256;

/// mothership's hidden subcommand that runs [`run`]:
/// `mothership egress-bridge <socket> <port> -- <command>…`.
pub const COMMAND: &str = "egress-bridge";

/// Relays connections to `port` on the loopback to `socket` while `argv` runs, and exits as it
/// did: with its code, or 128 and the signal that ended it.
pub fn run(socket: &Path, port: u16, argv: &[String]) -> io::Result<ExitCode> {
    let proxy = std::env::var("MOTHERSHIP_GERRIT_PROXY").ok();
    run_with_proxy(socket, port, argv, proxy.as_deref())
}

fn run_with_proxy(
    socket: &Path,
    port: u16,
    argv: &[String],
    proxy: Option<&str>,
) -> io::Result<ExitCode> {
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("nothing to run"))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    if let Some(url) = proxy
        && let Some(port) = url
            .strip_prefix(&format!("http://{LOOPBACK}:"))
            .and_then(|s| s.parse::<u16>().ok())
    {
        let gerrit = TcpListener::bind((LOOPBACK, port))?;
        let target = socket.with_file_name("gerrit.sock");
        std::thread::spawn(move || accept(&gerrit, &target));
    }
    let socket = socket.to_path_buf();
    std::thread::spawn(move || accept(&listener, &socket));
    let status = Command::new(program).args(rest).status()?;
    let code = status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1);
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

fn accept(listener: &TcpListener, socket: &Path) {
    let open = Arc::new(AtomicUsize::new(0));
    for client in listener.incoming().filter_map(Result::ok) {
        if open.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let (socket, open) = (socket.to_path_buf(), Arc::clone(&open));
        std::thread::spawn(move || {
            // A client whose proxy cannot be reached sees its connection closed.
            if let Ok(proxy) = UnixStream::connect(&socket) {
                relay(&client, &proxy);
            }
            open.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

/// Bytes both ways until each side has closed its half.
fn relay(client: &TcpStream, proxy: &UnixStream) {
    let (Ok(up_from), Ok(up_to)) = (client.try_clone(), proxy.try_clone()) else {
        return;
    };
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut &up_from, &mut &up_to);
        let _ = up_to.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut &*proxy, &mut &*client);
    // Both halves: once the proxy has closed, as it does an idle connection, nothing more goes
    // up either, and the `up` thread must not wait on a client that never closes.
    let _ = client.shutdown(Shutdown::Both);
    let _ = up.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn relays_the_loopback_to_the_socket_while_the_command_runs() {
        check_relay(false);
    }

    #[test]
    fn relays_the_gerrit_port_to_gerrit_sock() {
        check_relay(true);
    }

    fn check_relay(gerrit: bool) {
        let dir = std::env::temp_dir().join(format!("ms-bridge-{gerrit}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("proxy.sock");
        let proxy = match std::os::unix::net::UnixListener::bind(if gerrit {
            dir.join("gerrit.sock")
        } else {
            socket.clone()
        }) {
            Ok(proxy) => proxy,
            // Under an agent's own sandbox, which refuses Unix sockets.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("skipped: cannot make a Unix socket here: {e}");
                return;
            }
            Err(e) => panic!("binding {}: {e}", socket.display()),
        };
        std::thread::spawn(move || {
            let (mut s, _) = proxy.accept().unwrap();
            let mut got = [0; 4];
            s.read_exact(&mut got).unwrap();
            s.write_all(&got.map(|b| b.to_ascii_uppercase())).unwrap();
        });
        let host = if gerrit { LOOPBACK } else { "127.0.0.1" };
        let port = TcpListener::bind((host, 0))
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let script = format!(
            "exec 3<>/dev/tcp/{host}/{port} && printf ping >&3 && read -r -n 4 got <&3 && \
             [ \"$got\" = PING ] && exit 7"
        );
        // bash for its `/dev/tcp`; where there is none, only the exit code is checked.
        let argv = if Path::new("/bin/bash").exists() {
            ["/bin/bash", "-c", &script].map(String::from).to_vec()
        } else {
            ["/bin/sh", "-c", "exit 7"].map(String::from).to_vec()
        };
        let url = gerrit.then(|| format!("http://{host}:{port}"));
        let egress = if gerrit { 0 } else { port };
        assert_eq!(
            run_with_proxy(&socket, egress, &argv, url.as_deref()).unwrap(),
            ExitCode::from(7)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
