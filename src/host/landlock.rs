//! The Landlock domain a bubblewrap run's program starts in, which lets it connect to the Unix
//! sockets it made itself and to none made outside it, by path or abstract: `OpenTofu`'s
//! providers answer it over a socket in its `TMPDIR`, while ssh-agent, the user bus, Docker and
//! X11 stay out of reach. Where the kernel lacks Landlock ABI 9, [`super::seccomp`]
//! refuses the run Unix sockets altogether instead.

use std::{path::Path, sync::OnceLock};

/// mothership's hidden subcommand that runs [`run`]: `mothership unix-scope <program> <args>…`.
pub const COMMAND: &str = "unix-scope";

/// Where the run starts mothership for [`COMMAND`]: in bubblewrap's own `/dev`, since the
/// session's rules may hide where mothership is installed.
const AT: &str = "/dev/mothership";

/// The domain: connecting to a path socket (`ResolveUnix`) or an abstract one is refused unless
/// its server is in the same domain. No rule grants a path: nothing outside is reachable.
#[cfg(target_os = "linux")]
fn ruleset() -> Result<landlock::RulesetCreated, landlock::RulesetError> {
    use landlock::{AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, Scope};
    Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::ResolveUnix)?
        .scope(Scope::AbstractUnixSocket)?
        .create()
}

/// Whether this kernel can hold a run to its own Unix sockets; asked once, since the seccomp
/// filter written at startup and every run's command line must agree.
pub fn supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    #[cfg(target_os = "linux")]
    let probe = || ruleset().is_ok();
    #[cfg(not(target_os = "linux"))]
    let probe = || false;
    *SUPPORTED.get_or_init(probe)
}

/// bubblewrap's `args`, ending in `--`, with `exe` (mothership) bound at [`AT`] and started
/// there as [`COMMAND`] before the program.
pub fn wrap(args: &mut Vec<String>, exe: &Path) {
    let at = args.len().saturating_sub(1);
    let bind = ["--ro-bind".into(), exe.display().to_string(), AT.into()];
    args.splice(at..at, bind);
    args.extend([AT.into(), COMMAND.into()]);
}

/// Enters the domain and runs `argv` in this process's place; returns only if it cannot.
#[cfg(target_os = "linux")]
pub fn run(argv: &[String]) -> anyhow::Error {
    use anyhow::Context;
    use std::os::unix::process::CommandExt;
    let Some((program, rest)) = argv.split_first() else {
        return anyhow::anyhow!("nothing to run");
    };
    if let Err(e) = ruleset()
        .and_then(landlock::RulesetCreated::restrict_self)
        .context("entering the Landlock domain")
    {
        return e;
    }
    let e = std::process::Command::new(program).args(rest).exec();
    anyhow::Error::new(e).context(format!("starting {program}"))
}

#[cfg(not(target_os = "linux"))]
pub fn run(_: &[String]) -> anyhow::Error {
    anyhow::anyhow!("Landlock is only Linux's")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_the_program_through_mothership() {
        let mut args = vec!["--dev".into(), "/dev".into(), "--".into()];
        wrap(&mut args, Path::new("/opt/mothership"));
        assert_eq!(
            args,
            [
                "--dev",
                "/dev",
                "--ro-bind",
                "/opt/mothership",
                AT,
                "--",
                AT,
                COMMAND
            ]
        );
    }

    /// The domain as this kernel enforces it, on a thread of its own, since it stays for good.
    #[cfg(target_os = "linux")]
    #[test]
    fn reaches_only_its_own_sockets() {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
        let d = std::env::temp_dir().join(format!("mothership-ll-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        // An agent's own sandbox may refuse Unix sockets, and an older kernel Landlock's
        // `ResolveUnix`. Only those skip; any other failure fails.
        let Ok(_outside) = UnixListener::bind(d.join("outside")) else {
            eprintln!("skipped: no Unix sockets here");
            return std::fs::remove_dir_all(&d).unwrap();
        };
        if !supported() {
            eprintln!("skipped: this kernel has no Landlock ABI 9");
            return std::fs::remove_dir_all(&d).unwrap();
        }
        let name = format!("mothership-ll-{}", std::process::id());
        let abstract_at = |n: &str| SocketAddr::from_abstract_name(n.as_bytes()).unwrap();
        let _abstract = UnixListener::bind_addr(&abstract_at(&name)).unwrap();
        let dir = d.clone();
        std::thread::spawn(move || {
            ruleset().unwrap().restrict_self().unwrap();
            let _own = UnixListener::bind(dir.join("own")).unwrap();
            let own_abstract = format!("{name}-own");
            let _own_abstract = UnixListener::bind_addr(&abstract_at(&own_abstract)).unwrap();
            assert!(UnixStream::connect(dir.join("own")).is_ok());
            assert!(UnixStream::connect_addr(&abstract_at(&own_abstract)).is_ok());
            assert!(UnixStream::connect(dir.join("outside")).is_err());
            assert!(UnixStream::connect_addr(&abstract_at(&name)).is_err());
        })
        .join()
        .unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }
}
