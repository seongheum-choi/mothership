//! The control socket `<home>/cli.sock`, through which `mothership session` asks the running
//! instance. It is a Unix socket only its user may open, so nothing it answers or does is
//! reachable through the tunnel, which carries the HTTP port.

use crate::{instance::Instance, linear::Linear, session::Registry};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

/// The most a request may be: a reply body is a comment, far below this.
const MAX_REQUEST: u64 = 1 << 20;

/// What the CLI asks; it sends one as JSON, closes its side and reads the [`Answer`].
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Request {
    Status {
        issue: String,
    },
    Reply {
        issue: String,
        body: String,
        dry_run: bool,
    },
}

/// The text to print, or why the request was refused.
#[derive(Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    pub text: String,
}

/// What the control socket's requests get; the composition root builds it.
pub struct Control {
    pub linear: Arc<Linear>,
    /// The Linear sessions' turns.
    pub turns: Arc<Registry<Linear>>,
    /// Refreshed before each request, so it sees the current repository list.
    pub instance: Arc<Instance>,
}

pub fn socket(home: &Path) -> PathBuf {
    home.join("cli.sock")
}

/// Listens on the control socket in `home`. Refuses to take it from another instance that
/// still answers there; a socket file left by one that has exited is replaced.
pub fn listen(home: &Path, control: Control) -> Result<()> {
    let path = socket(home);
    if std::os::unix::net::UnixStream::connect(&path).is_ok() {
        bail!("another mothership answers on {}", path.display());
    }
    crate::store::remove_if_present(&path)
        .with_context(|| format!("removing {}", path.display()))?;
    let listener =
        UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("making {} private", path.display()))?;
    tokio::spawn(accept(Arc::new(control), listener));
    Ok(())
}

/// Removes the socket file at shutdown, so the CLI says nothing runs instead of hanging.
pub fn remove(home: &Path) {
    let _ = std::fs::remove_file(socket(home));
}

async fn accept(control: Arc<Control>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(answer(control.clone(), stream));
            }
            Err(e) => {
                tracing::warn!("control socket: {e:#}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

async fn answer(control: Arc<Control>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut buf = Vec::new();
    let answer = match read.take(MAX_REQUEST).read_to_end(&mut buf).await {
        Ok(_) => match serde_json::from_slice::<Request>(&buf) {
            Ok(request) => handle(&control, request).await,
            Err(e) => Err(anyhow!("not a request: {e}")),
        },
        Err(e) => Err(anyhow!("reading the request: {e}")),
    };
    let answer = match answer {
        Ok(text) => Answer { ok: true, text },
        Err(e) => {
            tracing::warn!("control socket: refused: {e:#}");
            Answer {
                ok: false,
                text: format!("{e:#}"),
            }
        }
    };
    let bytes = serde_json::to_vec(&answer).expect("an answer serializes");
    if let Err(e) = write.write_all(&bytes).await {
        tracing::warn!("control socket: answering: {e:#}");
    }
}

async fn handle(control: &Control, request: Request) -> Result<String> {
    control.instance.refresh();
    let (linear, turns) = (&control.linear, &control.turns);
    match request {
        Request::Status { issue } => linear.session_status(turns, &issue).await,
        Request::Reply {
            issue,
            body,
            dry_run,
        } => linear.session_reply(turns, &issue, &body, dry_run).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_name_their_command() {
        let reply = Request::Reply {
            issue: "SH-1".into(),
            body: "go on".into(),
            dry_run: true,
        };
        let json = serde_json::to_value(&reply).unwrap();
        assert_eq!(json["command"], "reply");
        assert_eq!(serde_json::from_value::<Request>(json).unwrap(), reply);
        let unknown = serde_json::json!({ "command": "delete", "issue": "SH-1" });
        assert!(serde_json::from_value::<Request>(unknown).is_err());
    }
}
