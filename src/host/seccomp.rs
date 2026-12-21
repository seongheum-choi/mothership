//! The seccomp filter a bubblewrap run gets (`bwrap --seccomp`), which refuses it Unix sockets
//! where the kernel cannot keep them to the run ([`super::landlock`]): mounts hide files, but a
//! socket is how a process asks a service outside the sandbox (`systemd-run --user` over the
//! user bus, Docker, ssh-agent) to run something for it, and an abstract socket has no path a
//! mount could hide. Claude Code's sandbox refuses them the same way.

use std::path::Path;

/// The filter's file name in the run root, where mothership writes it at startup.
pub const FILE: &str = "seccomp.bpf";

/// `struct seccomp_data` offsets.
const NR: u32 = 0;
const ARCH: u32 = 4;
/// The low half of the first argument, on a little-endian machine.
const ARG0: u32 = 16;

const LD_W_ABS: u16 = 0x20;
const JEQ: u16 = 0x15;
const JGE: u16 = 0x35;
const RET: u16 = 0x06;

const ALLOW: u32 = 0x7fff_0000;
/// `SECCOMP_RET_ERRNO | EPERM`.
const REFUSE: u32 = 0x0005_0001;
const AF_UNIX: u32 = 1;
/// Syscall numbers with this bit set are x32's, which would reach `socket` by another number.
const X32: u32 = 0x4000_0000;
/// `io_uring_setup`, `io_uring_enter` and `io_uring_register`, the same on every architecture:
/// `io_uring`'s own socket operation never passes through seccomp.
const IO_URING: [u32; 3] = [425, 426, 427];

#[cfg(target_arch = "x86_64")]
const NATIVE: Option<(u32, u32)> = Some((0xc000_003e, 41));
#[cfg(target_arch = "aarch64")]
const NATIVE: Option<(u32, u32)> = Some((0xc000_00b7, 198));
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const NATIVE: Option<(u32, u32)> = None;

/// The filter as `bwrap --seccomp` reads it: `struct sock_filter`s in native byte order.
/// `io_uring` fails with `EPERM`, and so does `socket(AF_UNIX, …)` when `refuse_unix`, and
/// every call from another architecture's ABI (a 32-bit process's `socketcall` hides its
/// arguments). None on an architecture it has no syscall numbers for, where a run must not
/// start.
pub fn filter(refuse_unix: bool) -> Option<Vec<u8>> {
    let (arch, socket) = NATIVE?;
    let program = program(arch, refuse_unix.then_some(socket));
    Some(program.into_iter().flat_map(encode).collect())
}

/// `(code, jump if true, jump if false, k)`; jumps count instructions skipped.
type Insn = (u16, u8, u8, u32);

/// `socket`, the native `socket` syscall's number, when `socket(AF_UNIX, …)` is refused.
fn program(arch: u32, socket: Option<u32>) -> Vec<Insn> {
    let unix = match socket {
        Some(nr) => vec![
            (JEQ, 0, 2, nr),
            (LD_W_ABS, 0, 0, ARG0),
            (JEQ, 1, 0, AF_UNIX),
        ],
        None => Vec::new(),
    };
    // `n` more instructions before the last two: allow, then refuse. Each jump skips to one.
    let n = u8::try_from(unix.len()).expect("the socket check is three instructions");
    let mut prog = vec![
        (LD_W_ABS, 0, 0, ARCH),
        (JEQ, 0, 6 + n, arch),
        (LD_W_ABS, 0, 0, NR),
        (JGE, 4 + n, 0, X32),
        (JEQ, 3 + n, 0, IO_URING[0]),
        (JEQ, 2 + n, 0, IO_URING[1]),
        (JEQ, 1 + n, 0, IO_URING[2]),
    ];
    prog.extend(unix);
    prog.extend([(RET, 0, 0, ALLOW), (RET, 0, 0, REFUSE)]);
    prog
}

fn encode((code, jt, jf, k): Insn) -> Vec<u8> {
    let mut bytes = code.to_ne_bytes().to_vec();
    bytes.extend([jt, jf]);
    bytes.extend(k.to_ne_bytes());
    bytes
}

/// `bwrap` with `args`, started through `sh` so `filter` is open on fd 3 for `--seccomp 3`:
/// `std` cannot hand a child any other descriptor without `unsafe`.
pub fn wrapped(bwrap: &str, filter: &Path, args: Vec<String>) -> Vec<String> {
    let mut all: Vec<String> = ["/bin/sh", "-c", r#"exec "$@" 3<"$0""#]
        .map(String::from)
        .to_vec();
    all.extend([
        filter.display().to_string(),
        bwrap.into(),
        "--seccomp".into(),
        "3".into(),
    ]);
    all.extend(args);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCH_X: u32 = 0xc000_003e;

    /// What the filter answers for a call, run as the kernel runs a classic BPF program.
    fn answer(socket: Option<u32>, arch: u32, nr: u32, arg0: u32) -> u32 {
        let prog = program(ARCH_X, socket);
        let (mut pc, mut acc) = (0, 0);
        loop {
            let (code, jt, jf, k) = prog[pc];
            pc += 1;
            match code {
                LD_W_ABS => {
                    acc = match k {
                        NR => nr,
                        ARCH => arch,
                        ARG0 => arg0,
                        _ => panic!("loads only nr, arch and arg0"),
                    }
                }
                JEQ | JGE => {
                    let hit = if code == JEQ { acc == k } else { acc >= k };
                    pc += usize::from(if hit { jt } else { jf });
                }
                RET => return k,
                _ => panic!("unknown instruction {code:#x}"),
            }
        }
    }

    #[test]
    fn refuses_unix_sockets_only_when_asked() {
        for socket in [Some(41), None] {
            let answer = |arch, nr, arg0| answer(socket, arch, nr, arg0);
            let unix = if socket.is_some() { REFUSE } else { ALLOW };
            assert_eq!(answer(ARCH_X, 41, AF_UNIX), unix);
            assert_eq!(answer(ARCH_X, 41, 2), ALLOW, "AF_INET");
            assert_eq!(answer(ARCH_X, 41, 10), ALLOW, "AF_INET6");
            assert_eq!(answer(ARCH_X, 53, AF_UNIX), ALLOW, "socketpair");
            assert_eq!(answer(ARCH_X, 0, AF_UNIX), ALLOW, "read");
            for nr in IO_URING {
                assert_eq!(answer(ARCH_X, nr, 0), REFUSE);
            }
            assert_eq!(answer(ARCH_X, X32 | 0x29, AF_UNIX), REFUSE, "x32");
            assert_eq!(answer(0x4000_0003, 102, 0), REFUSE, "i386");
        }
        let bytes = filter(true).expect("tests run on x86_64 or aarch64");
        assert_eq!(bytes.len(), program(0, Some(0)).len() * 8);
        assert_eq!(filter(false).unwrap().len(), program(0, None).len() * 8);
    }

    /// The filter, mounts and Landlock domain as bubblewrap applies them, on this machine: with
    /// Unix sockets refused, and, where the kernel and a built mothership allow, kept to the run.
    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_closes_the_ways_out() {
        use std::os::{linux::net::SocketAddrExt, unix::net};
        use std::process::Command;
        const BWRAP: &str = "/usr/bin/bwrap";
        // bubblewrap cannot start under an agent's own sandbox, nor where it is missing or
        // user namespaces are off. Only that skips; any other failure fails.
        let plain = Command::new(BWRAP)
            .args(["--ro-bind", "/", "/", "/bin/true"])
            .output();
        if let Some(why) = match &plain {
            Err(e) => Some(e.to_string()),
            Ok(out) if !out.status.success() => Some(String::from_utf8_lossy(&out.stderr).into()),
            Ok(_) => None,
        } {
            eprintln!("skipped: bwrap cannot run here: {why}");
            return;
        }
        let base = std::env::temp_dir().join(format!("mothership-sc-{}", std::process::id()));
        std::fs::create_dir_all(base.join("ws")).unwrap();
        std::fs::create_dir_all(base.join("own")).unwrap();
        let d = std::fs::canonicalize(&base).unwrap();
        // What ssh-agent or a user's other services would listen on, by path and abstract.
        let _outside = net::UnixListener::bind(d.join("outside.sock")).unwrap();
        let name = format!("mothership-sc-{}", std::process::id());
        let abstract_at = net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let _abstract = net::UnixListener::bind_addr(&abstract_at).unwrap();
        // The test binary cannot be `mothership unix-scope`; the one `cargo test` built can.
        let built = (std::env::current_exe().unwrap().parent().unwrap().parent())
            .map(|dir| dir.join("mothership"))
            .filter(|bin| bin.exists());
        let mut ways = vec![("refused", None)];
        match built {
            Some(bin) if super::super::landlock::supported() => ways.push(("scoped", Some(bin))),
            _ => eprintln!("skipped the Landlock run: no Landlock ABI 9 or no built mothership"),
        }
        let free = |cmd: &str| {
            Command::new("/bin/sh")
                .args(["-c", cmd])
                .status()
                .unwrap()
                .success()
        };
        for (way, helper) in ways {
            let file = d.join(format!("own/{way}.bpf"));
            std::fs::write(&file, filter(helper.is_none()).unwrap()).unwrap();
            let mut args = super::super::bwrap::args(
                &serde_json::json!({}),
                &[d.join("ws")],
                &d.join("own"),
                None,
            );
            if let Some(bin) = &helper {
                super::super::landlock::wrap(&mut args, bin);
            }
            let made = wrapped(BWRAP, &file, args);
            let sandboxed = |cmd: &str| {
                Command::new(&made[0])
                    .args(&made[1..])
                    .args(["/bin/sh", "-c", cmd])
                    .current_dir(&d)
                    .status()
                    .unwrap()
                    .success()
            };
            assert!(sandboxed("echo > ws/a"), "{way}");
            let perl = |code: &str| format!("perl -MSocket -e '{code} or exit 1'");
            let connect = |to: &str| {
                perl(&format!(
                    "socket(S, AF_UNIX, SOCK_STREAM, 0) && connect(S, pack_sockaddr_un(\"{to}\"))"
                ))
            };
            // Served and reached inside the run, as OpenTofu's providers are.
            let own = |at: &str| {
                perl(&format!(
                    "socket(L, AF_UNIX, SOCK_STREAM, 0) && bind(L, pack_sockaddr_un(\"{at}\")) \
                     && listen(L, 1) && socket(C, AF_UNIX, SOCK_STREAM, 0) \
                     && connect(C, pack_sockaddr_un(\"{at}\"))"
                ))
            };
            if free(&connect("outside.sock")) {
                assert!(!sandboxed(&connect("outside.sock")), "{way}");
                assert!(!sandboxed(&connect(&format!("\\0{name}"))), "{way}");
                let ours = sandboxed(&own(&format!("own/{way}.sock")))
                    && sandboxed(&own(&format!("\\0{name}-{way}")));
                assert_eq!(ours, helper.is_some(), "{way}");
                assert!(sandboxed(&perl("socket(S, AF_INET, SOCK_STREAM, 0)")));
            } else {
                eprintln!("skipped the socket check: no perl to open one");
            }
            // The escape this filter closes: a command the user's systemd runs outside the
            // sandbox.
            let escape = "systemd-run --user --pipe --quiet true";
            if free(escape) {
                assert!(!sandboxed(escape), "{way}");
            } else {
                eprintln!("skipped the systemd-run check: no user manager to ask");
            }
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
