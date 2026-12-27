//! Linux renderer sandbox: no_new_privs, Landlock (best effort), seccomp-bpf.

use crate::bpf::{self, Cond, Entry, Insn, Rule};
use crate::Status;
use std::io;

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xC000_003E; // AUDIT_ARCH_X86_64
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xC000_00B7; // AUDIT_ARCH_AARCH64

const SECCOMP_SET_MODE_FILTER: libc::c_long = 1;
const SECCOMP_FILTER_FLAG_TSYNC: libc::c_long = 1;

/// The syscall allowlist. Anything not listed gets `EPERM` (or kills the
/// process with `RH_SANDBOX_STRICT=1`). Hot syscalls come first because the
/// program is a linear chain. `pid` is the process id captured at install
/// time, used to restrict `tgkill` to the process itself.
fn allowlist(pid: u32) -> Vec<Entry> {
    use libc::*;
    let a = |nr: c_long| Entry { nr: nr as u32, rule: Rule::Allow };
    let when = |nr: c_long, conds: Vec<Cond>| Entry { nr: nr as u32, rule: Rule::When(conds) };
    let mut v: Vec<Entry> = Vec::new();

    // Futexes, I/O on descriptors that already exist, time.
    v.extend([
        a(SYS_futex),
        a(SYS_read),
        a(SYS_write),
        a(SYS_clock_gettime),
        a(SYS_recvmsg),
        a(SYS_sendmsg),
        a(SYS_close),
        a(SYS_ppoll),
        a(SYS_epoll_pwait),
        a(SYS_epoll_ctl),
        a(SYS_epoll_create1),
        a(SYS_eventfd2),
        a(SYS_readv),
        a(SYS_writev),
        a(SYS_pread64),
        a(SYS_pwrite64),
        a(SYS_lseek),
        a(SYS_fstat),
        a(SYS_recvfrom),
        // sendto only without a destination address (connected sockets).
        when(SYS_sendto, vec![Cond::Zero64(4)]),
        a(SYS_shutdown),
        a(SYS_pipe2),
        a(SYS_dup),
        a(SYS_dup3),
        a(SYS_getsockopt),
        a(SYS_setsockopt),
        a(SYS_getsockname),
        a(SYS_getpeername),
        a(SYS_clock_getres),
        a(SYS_clock_nanosleep),
        a(SYS_nanosleep),
        a(SYS_gettimeofday),
    ]);
    #[cfg(target_arch = "x86_64")]
    v.extend([a(SYS_poll), a(SYS_epoll_wait), a(SYS_time)]);

    // Descriptor control: a fixed set of fcntl commands and ioctl requests.
    v.push(when(
        SYS_fcntl,
        vec![Cond::Eq32(
            1,
            [F_GETFD, F_SETFD, F_GETFL, F_SETFL, F_DUPFD, F_DUPFD_CLOEXEC]
                .iter()
                .map(|c| *c as u32)
                .collect(),
        )],
    ));
    v.push(when(
        SYS_ioctl,
        vec![Cond::Eq32(1, vec![FIONREAD as u32, FIONBIO as u32, FIOCLEX as u32])],
    ));

    // Memory. mmap and mprotect never get PROT_WRITE and PROT_EXEC together
    // (protection is argument 2 of both).
    let not_wx = || vec![Cond::NotAllBits32(2, (PROT_WRITE | PROT_EXEC) as u32)];
    v.push(when(SYS_mmap, not_wx()));
    v.push(when(SYS_mprotect, not_wx()));
    v.extend([a(SYS_munmap), a(SYS_madvise), a(SYS_mremap), a(SYS_brk)]);

    // Threads. clone only with CLONE_THREAD (flags are argument 0 on both
    // x86-64 and aarch64); clone3 reports ENOSYS so glibc falls back to clone.
    v.push(when(SYS_clone, vec![Cond::AnyBits32(0, CLONE_THREAD as u32)]));
    v.push(Entry { nr: SYS_clone3 as u32, rule: Rule::Errno(ENOSYS) });
    v.extend([
        a(SYS_set_robust_list),
        a(SYS_get_robust_list),
        a(SYS_rseq),
        a(SYS_sched_yield),
        a(SYS_sched_getaffinity),
        a(SYS_set_tid_address),
        a(SYS_getcpu),
        a(SYS_exit),
        a(SYS_exit_group),
        a(SYS_sched_getparam),
        a(SYS_sched_getscheduler),
    ]);
    // A thread may lower its own priority (which: PRIO_PROCESS, who: itself).
    v.push(when(SYS_setpriority, vec![Cond::Eq32(0, vec![0]), Cond::Eq32(1, vec![0]), Cond::Eq32(2, (1..=19).collect())]));

    // Signals. tgkill only to this process (handlers, abort, raise).
    v.extend([a(SYS_rt_sigaction), a(SYS_rt_sigprocmask), a(SYS_rt_sigreturn), a(SYS_sigaltstack)]);
    v.push(when(SYS_tgkill, vec![Cond::Eq32(0, vec![pid])]));

    // Identity, randomness, misc.
    v.extend([
        a(SYS_getpid),
        a(SYS_gettid),
        a(SYS_getuid),
        a(SYS_geteuid),
        a(SYS_getgid),
        a(SYS_getegid),
        a(SYS_getrandom),
        a(SYS_uname),
        a(SYS_getrlimit),
        a(SYS_restart_syscall),
    ]);
    v.push(when(SYS_prctl, vec![Cond::Eq32(0, vec![PR_SET_NAME as u32, PR_GET_NAME as u32])]));
    // prlimit64 only to read the limits of the calling process (pid 0, no new limit).
    v.push(when(SYS_prlimit64, vec![Cond::Eq32(0, vec![0]), Cond::Zero64(2)]));
    v
}

/// Build the seccomp program for this architecture.
fn build_filter(strict: bool, pid: u32) -> Result<Vec<Insn>, String> {
    let default = if strict { bpf::RET_KILL_PROCESS } else { bpf::ret_errno(libc::EPERM) };
    bpf::build(AUDIT_ARCH, cfg!(target_arch = "x86_64"), &allowlist(pid), default)
}

// --- Landlock -------------------------------------------------------------

const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
/// ABI 8: apply the ruleset to every thread of the process.
const LANDLOCK_RESTRICT_SELF_TSYNC: u32 = 1 << 3;

/// `struct landlock_ruleset_attr` up to ABI 4 (the kernel zero-fills a
/// shorter struct, so ABI 1 passes only the first field).
#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

/// Filesystem access rights handled by each ABI version (all of them).
fn handled_fs(abi: i64) -> u64 {
    let mut m: u64 = (1 << 13) - 1; // EXECUTE .. MAKE_SYM (ABI 1)
    if abi >= 2 {
        m |= 1 << 13; // REFER
    }
    if abi >= 3 {
        m |= 1 << 14; // TRUNCATE
    }
    if abi >= 5 {
        m |= 1 << 15; // IOCTL_DEV
    }
    m
}

/// Deny all filesystem access (and TCP bind/connect with ABI 4) for paths
/// resolved from now on. Returns whether it was applied. Landlock needs
/// `no_new_privs` already set. Existing descriptors keep working. Before
/// ABI 8 the restriction covers only the calling thread and threads it
/// creates afterwards, so call this before spawning threads; seccomp is the
/// layer that covers every thread.
fn landlock() -> bool {
    // SAFETY: querying the ABI version takes a null attribute.
    let abi = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 1 {
        return false; // ENOSYS or EOPNOTSUPP: not available.
    }
    let attr = RulesetAttr {
        handled_access_fs: handled_fs(abi as i64),
        handled_access_net: if abi >= 4 { 0b11 } else { 0 }, // BIND_TCP | CONNECT_TCP
    };
    let size = if abi >= 4 { std::mem::size_of::<RulesetAttr>() } else { 8 };
    // SAFETY: attr is a valid struct of at least `size` bytes.
    let fd = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, &attr as *const RulesetAttr, size, 0u32) };
    if fd < 0 {
        return false;
    }
    let fd = fd as libc::c_int;
    let mut ok = false;
    if abi >= 8 {
        // SAFETY: fd is a ruleset descriptor we own.
        ok = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, fd, LANDLOCK_RESTRICT_SELF_TSYNC) } == 0;
    }
    if !ok {
        // SAFETY: as above.
        ok = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, fd, 0u32) } == 0;
    }
    // SAFETY: closing the ruleset descriptor we created.
    unsafe { libc::close(fd) };
    ok
}

pub fn enter() -> Result<Status, String> {
    let strict = std::env::var("RH_SANDBOX_STRICT").map(|v| v == "1").unwrap_or(false);
    // SAFETY: getpid has no preconditions.
    let pid = unsafe { libc::getpid() } as u32;
    // Everything that allocates happens before the filter goes in.
    let insns = build_filter(strict, pid)?;
    let filters: Vec<libc::sock_filter> = insns
        .iter()
        .map(|i| libc::sock_filter { code: i.code, jt: i.jt, jf: i.jf, k: i.k })
        .collect();
    let prog = libc::sock_fprog { len: filters.len() as u16, filter: filters.as_ptr() as *mut libc::sock_filter };

    let mut layers = Vec::new();
    // SAFETY: plain prctl with integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!("PR_SET_NO_NEW_PRIVS: {}", io::Error::last_os_error()));
    }
    layers.push("no_new_privs");
    // Landlock first: seccomp forbids its syscalls.
    if landlock() {
        layers.push("landlock");
    }
    // SAFETY: prog points at a valid filter array that outlives the call.
    let r = unsafe {
        libc::syscall(libc::SYS_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_TSYNC, &prog as *const libc::sock_fprog)
    };
    if r != 0 {
        // TSYNC failure returns the tid of a thread that blocked it.
        return Err(format!("seccomp: {} (result {r})", io::Error::last_os_error()));
    }
    layers.push(if strict { "seccomp-strict" } else { "seccomp" });
    Ok(Status::Applied { layers })
}

pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        // SAFETY: the pointer and length describe the unfilled tail of buf.
        let n = unsafe { libc::getrandom(buf[off..].as_mut_ptr() as *mut libc::c_void, buf.len() - off, 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty getrandom result"));
        }
        off += n as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bpf::{ret_errno, run, RET_ALLOW, RET_KILL_PROCESS};
    use libc::*;

    const PID: u32 = 4242;

    fn call(nr: c_long, args: [u64; 6]) -> u32 {
        run(&build_filter(false, PID).unwrap(), AUDIT_ARCH, nr as u32, args)
    }

    #[test]
    fn program_is_well_formed() {
        let p = build_filter(false, PID).unwrap();
        assert!(p.len() < 4096);
        assert!(p.len() > 100);
        assert!(build_filter(true, PID).is_ok());
    }

    #[test]
    fn default_and_denied_calls() {
        for nr in [SYS_openat, SYS_socket, SYS_connect, SYS_bind, SYS_execve, SYS_ptrace, SYS_kill, SYS_bpf, SYS_seccomp, SYS_unshare] {
            assert_eq!(call(nr, [0; 6]), ret_errno(EPERM), "nr {nr}");
        }
        let strict = run(&build_filter(true, PID).unwrap(), AUDIT_ARCH, SYS_socket as u32, [0; 6]);
        assert_eq!(strict, RET_KILL_PROCESS);
        assert_eq!(run(&build_filter(false, PID).unwrap(), 0x4000_0003, SYS_read as u32, [0; 6]), RET_KILL_PROCESS);
    }

    #[test]
    fn memory_rules() {
        let prot = |p: i32| [0, 4096, p as u64, 0, 0, 0];
        for nr in [SYS_mmap, SYS_mprotect] {
            assert_eq!(call(nr, prot(PROT_READ | PROT_WRITE)), RET_ALLOW);
            assert_eq!(call(nr, prot(PROT_READ | PROT_EXEC)), RET_ALLOW);
            assert_eq!(call(nr, prot(PROT_READ | PROT_WRITE | PROT_EXEC)), ret_errno(EPERM));
            assert_eq!(call(nr, prot(PROT_WRITE | PROT_EXEC)), ret_errno(EPERM));
        }
    }

    #[test]
    fn thread_and_signal_rules() {
        let flags = |f: i32| [f as u64, 0, 0, 0, 0, 0];
        assert_eq!(call(SYS_clone, flags(CLONE_VM | CLONE_THREAD | CLONE_SIGHAND)), RET_ALLOW);
        assert_eq!(call(SYS_clone, flags(SIGCHLD)), ret_errno(EPERM));
        assert_eq!(call(SYS_clone3, [0; 6]), ret_errno(ENOSYS));
        assert_eq!(call(SYS_tgkill, [PID as u64, 1, 6, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_tgkill, [1, 1, 9, 0, 0, 0]), ret_errno(EPERM));
    }

    #[test]
    fn argument_restricted_calls() {
        assert_eq!(call(SYS_ioctl, [3, FIONREAD as u64, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_ioctl, [3, TIOCSTI as u64, 0, 0, 0, 0]), ret_errno(EPERM));
        assert_eq!(call(SYS_prctl, [PR_SET_NAME as u64, 0, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_prctl, [PR_SET_DUMPABLE as u64, 0, 0, 0, 0, 0]), ret_errno(EPERM));
        assert_eq!(call(SYS_prlimit64, [0, RLIMIT_STACK as u64, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_prlimit64, [0, RLIMIT_STACK as u64, 0x1000, 0, 0, 0]), ret_errno(EPERM));
        assert_eq!(call(SYS_prlimit64, [77, RLIMIT_STACK as u64, 0, 0, 0, 0]), ret_errno(EPERM));
        assert_eq!(call(SYS_setpriority, [0, 0, 5, 0, 0, 0]), RET_ALLOW);
        for other in [[0, 0, 0, 0, 0, 0], [0, 0, -5i64 as u64, 0, 0, 0], [0, 77, 5, 0, 0, 0], [1, 0, 5, 0, 0, 0]] {
            assert_eq!(call(SYS_setpriority, other), ret_errno(EPERM), "{other:?}");
        }
        assert_eq!(call(SYS_fcntl, [3, F_GETFL as u64, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_fcntl, [3, F_SETOWN as u64, 0, 0, 0, 0]), ret_errno(EPERM));
        assert_eq!(call(SYS_sendto, [3, 0, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(SYS_sendto, [3, 0, 0, 0, 0x7000, 16]), ret_errno(EPERM));
    }
}
