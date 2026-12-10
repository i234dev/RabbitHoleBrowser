//! Starting and watching renderer processes. See docs/multiprocess.md
//! ("Transport", "Liveness and crashes").
//!
//! The browser creates a socketpair ([`super::transport::Channel::pair_for_child`]),
//! keeps one end and gives the other to the child as fd [`CHILD_FD`]. The
//! child end is created close-on-exec, so it never leaks into other children;
//! only the `dup2` in `pre_exec` produces an inheritable copy, in the one
//! child that should have it.

// Not wired into the browser yet.
#![allow(dead_code)]

use super::transport::Channel;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};

/// The descriptor number of the channel in a renderer process.
pub const CHILD_FD: i32 = 3;

/// Starts `cmd` with `child_end` as fd 3. On Linux the child gets
/// `PR_SET_PDEATHSIG(SIGKILL)` so it dies with the browser (the signal is tied
/// to the thread that spawned it: spawn from a thread that lives as long as
/// the renderer, or rely on the EOF exit as well). The parent's copy of the
/// child end is closed once the spawn returns.
pub fn spawn_with_channel(mut cmd: Command, child_end: OwnedFd) -> io::Result<Child> {
    let raw = child_end.as_raw_fd();
    #[cfg(target_os = "linux")]
    // SAFETY: getpid is async-signal-safe and has no preconditions.
    let parent = unsafe { libc::getpid() };
    // SAFETY: the closure runs between fork and exec and only calls
    // async-signal-safe functions (dup2, fcntl, prctl, getppid) without
    // allocating or taking locks.
    unsafe {
        cmd.pre_exec(move || {
            if raw == CHILD_FD {
                // Already in place: just make it inheritable.
                let flags = libc::fcntl(CHILD_FD, libc::F_GETFD);
                if flags < 0 || libc::fcntl(CHILD_FD, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            } else if libc::dup2(raw, CHILD_FD) < 0 {
                // dup2 leaves FD_CLOEXEC clear on the new descriptor.
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // The parent may have died before prctl took effect.
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
            }
            Ok(())
        });
    }
    let result = cmd.spawn();
    drop(child_end);
    result
}

static INHERITED_TAKEN: AtomicBool = AtomicBool::new(false);

/// Child side: takes ownership of the inherited fd 3 as a [`Channel`].
/// Validates that it is a socket and marks it close-on-exec. May be called
/// once per process.
pub fn channel_from_inherited_fd() -> io::Result<Channel> {
    if INHERITED_TAKEN.swap(true, Ordering::SeqCst) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "inherited channel already taken"));
    }
    // SAFETY: zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on an arbitrary descriptor number is safe; it fails with EBADF if unused.
    if unsafe { libc::fstat(CHILD_FD as RawFd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode as u32 & libc::S_IFMT as u32) != libc::S_IFSOCK as u32 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "fd 3 is not a socket"));
    }
    // SAFETY: fd 3 is open (fstat succeeded) and, by the spawn contract, ours alone.
    let fd = unsafe { OwnedFd::from_raw_fd(CHILD_FD as RawFd) };
    // SAFETY: valid fd.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Channel::from_owned_fd(fd)
}

/// Tests cannot be started with `--renderer`: they install a command that
/// runs a test function playing the renderer instead.
#[cfg(test)]
pub static RENDERER_COMMAND_FOR_TESTS: std::sync::OnceLock<fn() -> Command> = std::sync::OnceLock::new();

/// The command that starts a renderer: this executable with `--renderer`.
/// `RH_RENDERER_EXE` overrides the executable (tests, debugging).
pub fn renderer_command() -> io::Result<Command> {
    #[cfg(test)]
    if let Some(make) = RENDERER_COMMAND_FOR_TESTS.get() {
        return Ok(make());
    }
    let exe = match std::env::var_os("RH_RENDERER_EXE") {
        Some(p) if !p.is_empty() => std::path::PathBuf::from(p),
        _ => std::env::current_exe()?,
    };
    let mut cmd = Command::new(exe);
    cmd.arg("--renderer");
    Ok(cmd)
}

/// Human readable exit status for crash reports.
pub fn describe_exit(status: ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exited with code {code}");
    }
    if let Some(sig) = status.signal() {
        let name = match sig {
            libc::SIGSEGV => " (SIGSEGV)",
            libc::SIGBUS => " (SIGBUS)",
            libc::SIGILL => " (SIGILL)",
            libc::SIGFPE => " (SIGFPE)",
            libc::SIGABRT => " (SIGABRT)",
            libc::SIGKILL => " (SIGKILL)",
            libc::SIGTRAP => " (SIGTRAP)",
            libc::SIGTERM => " (SIGTERM)",
            _ => "",
        };
        return format!("killed by signal {sig}{name}");
    }
    "ended with unknown status".to_string()
}

#[cfg(test)]
mod tests {
    use super::super::shm::SharedBuffer;
    use super::*;
    use std::os::fd::AsFd;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const ENV: &str = "RH_IPC_TEST_CHILD";
    const CHILD_TEST: &str = "gui::ipc::child::tests::child_entry";

    /// Not a test by itself: the parent tests re-run this binary on this
    /// function with `RH_IPC_TEST_CHILD` set, and it then plays the renderer.
    #[test]
    fn child_entry() {
        let Ok(mode) = std::env::var(ENV) else { return };
        if mode == "exit7" {
            std::process::exit(7);
        }
        let ch = match channel_from_inherited_fd() {
            Ok(c) => c,
            Err(_) => std::process::exit(2),
        };
        match mode.as_str() {
            "echo" => loop {
                match ch.recv() {
                    Ok(Some(m)) => {
                        let fds: Vec<_> = m.fds.iter().map(|f| f.as_fd()).collect();
                        if ch.send(m.kind, &m.payload, &fds).is_err() {
                            std::process::exit(4);
                        }
                    }
                    Ok(None) => std::process::exit(0),
                    Err(_) => std::process::exit(3),
                }
            },
            "segv" => {
                let _ = ch.recv();
                // SAFETY: restore the default action (the test harness may
                // have a handler), then raise the signal.
                unsafe {
                    libc::signal(libc::SIGSEGV, libc::SIG_DFL);
                    libc::raise(libc::SIGSEGV);
                }
                std::process::exit(5);
            }
            _ => std::process::exit(6),
        }
    }

    fn spawn_child(mode: &str) -> (Channel, Child) {
        let (parent, child_end) = Channel::pair_for_child().unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([CHILD_TEST, "--exact", "--nocapture", "--test-threads=1"])
            .env(ENV, mode)
            .stdout(Stdio::null());
        let child = spawn_with_channel(cmd, child_end).unwrap();
        (parent, child)
    }

    fn wait_timeout(child: &mut Child) -> ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(s) = child.try_wait().unwrap() {
                return s;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn echo_with_shared_memory_fd() {
        let (ch, mut child) = spawn_child("echo");
        ch.send(1, b"hello", &[]).unwrap();
        let m = ch.recv().unwrap().unwrap();
        assert_eq!((m.kind, &m.payload[..]), (1, &b"hello"[..]));
        ch.send(2, &vec![9u8; 3 << 20], &[]).unwrap();
        assert_eq!(ch.recv().unwrap().unwrap().payload.len(), 3 << 20);

        let len = 64 * 1024;
        let mut buf = SharedBuffer::create(len).unwrap();
        for (i, p) in buf.as_mut_slice_u32().iter_mut().enumerate() {
            *p = i as u32 ^ 0xa5a5_0000;
        }
        ch.send(3, b"buf", &[buf.fd()]).unwrap();
        let mut m = ch.recv().unwrap().unwrap();
        assert_eq!(m.fds.len(), 1);
        let ro = SharedBuffer::map_readonly(m.fds.pop().unwrap(), len).unwrap();
        for (i, p) in ro.as_slice_u32().iter().enumerate() {
            assert_eq!(*p, i as u32 ^ 0xa5a5_0000);
        }
        drop(ch);
        let status = wait_timeout(&mut child);
        assert!(status.success(), "{}", describe_exit(status));
    }

    #[test]
    fn child_exits_when_parent_channel_drops() {
        let (ch, mut child) = spawn_child("echo");
        ch.send(1, b"x", &[]).unwrap();
        ch.recv().unwrap().unwrap();
        drop(ch);
        let status = wait_timeout(&mut child);
        assert_eq!(describe_exit(status), "exited with code 0");
    }

    #[test]
    fn segv_child_is_reported() {
        let (ch, mut child) = spawn_child("segv");
        ch.send(1, b"go", &[]).unwrap();
        match ch.recv() {
            Ok(None) | Err(_) => {}
            Ok(Some(_)) => panic!("unexpected message from crashing child"),
        }
        let status = wait_timeout(&mut child);
        assert_eq!(status.signal(), Some(libc::SIGSEGV));
        assert_eq!(describe_exit(status), "killed by signal 11 (SIGSEGV)");
    }

    #[test]
    fn exit_code_is_reported() {
        let (ch, mut child) = spawn_child("exit7");
        let status = wait_timeout(&mut child);
        assert_eq!(describe_exit(status), "exited with code 7");
        // The child never touched the socket and is gone: EOF.
        assert!(matches!(ch.recv(), Ok(None) | Err(_)));
    }

    #[test]
    fn describe_exit_names() {
        assert_eq!(describe_exit(ExitStatus::from_raw(libc::SIGABRT)), "killed by signal 6 (SIGABRT)");
        assert_eq!(describe_exit(ExitStatus::from_raw(libc::SIGKILL)), "killed by signal 9 (SIGKILL)");
        assert_eq!(describe_exit(ExitStatus::from_raw(3 << 8)), "exited with code 3");
    }

    #[test]
    fn renderer_command_uses_override() {
        // Only checks the default shape; the test override is process-global
        // state that the host tests install.
        if RENDERER_COMMAND_FOR_TESTS.get().is_some() {
            return;
        }
        let cmd = renderer_command().unwrap();
        assert!(cmd.get_args().any(|a| a == "--renderer"));
    }
}
