//! Sandbox tests. The sandbox cannot be undone, so every test that enters it
//! re-executes this test binary as a child (`RH_SANDBOX_TEST_CHILD=<mode>`)
//! and the child test function does the work; the parent checks the exit
//! status. Without the variable the test function is the parent.
#![cfg(unix)]

use rabbithole_sandbox::{enter_renderer_sandbox, random_bytes, Status};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;

const CHILD_VAR: &str = "RH_SANDBOX_TEST_CHILD";

fn child_mode() -> Option<String> {
    std::env::var(CHILD_VAR).ok()
}

/// Re-run the named test in a child process and return (status, stderr).
fn run_child(test: &str, mode: &str, env: &[(&str, String)]) -> std::process::Output {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD_VAR, mode)
        .env("RUST_BACKTRACE", "1")
        .env_remove("RH_SANDBOX")
        .env_remove("RH_SANDBOX_STRICT");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn child")
}

fn temp_file(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("rh-sandbox-{tag}-{}", std::process::id()));
    std::fs::write(&p, b"secret").unwrap();
    p
}

fn assert_child_ok(out: &std::process::Output) {
    assert!(
        out.status.success(),
        "child failed: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// --- fd passing helpers -----------------------------------------------------

fn send_fd(sock: RawFd, fd: RawFd) {
    // SAFETY: builds a one-descriptor SCM_RIGHTS message in a local buffer.
    unsafe {
        let mut byte = 0u8;
        let mut iov = libc::iovec { iov_base: &mut byte as *mut u8 as *mut _, iov_len: 1 };
        let mut buf = [0u8; 64];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buf.as_mut_ptr() as *mut _;
        msg.msg_controllen = libc::CMSG_SPACE(4) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(4) as _;
        std::ptr::copy_nonoverlapping(&fd as *const RawFd as *const u8, libc::CMSG_DATA(c), 4);
        assert_eq!(libc::sendmsg(sock, &msg, 0), 1, "sendmsg: {}", std::io::Error::last_os_error());
    }
}

fn recv_fd(sock: RawFd) -> RawFd {
    // SAFETY: receives into local buffers and reads back one descriptor.
    unsafe {
        let mut byte = 0u8;
        let mut iov = libc::iovec { iov_base: &mut byte as *mut u8 as *mut _, iov_len: 1 };
        let mut buf = [0u8; 64];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buf.as_mut_ptr() as *mut _;
        msg.msg_controllen = libc::CMSG_SPACE(4) as _;
        assert_eq!(libc::recvmsg(sock, &mut msg, 0), 1, "recvmsg: {}", std::io::Error::last_os_error());
        let c = libc::CMSG_FIRSTHDR(&msg);
        assert!(!c.is_null() && (*c).cmsg_type == libc::SCM_RIGHTS);
        let mut fd: RawFd = -1;
        std::ptr::copy_nonoverlapping(libc::CMSG_DATA(c), &mut fd as *mut RawFd as *mut u8, 4);
        fd
    }
}

/// Tries to create shared memory: a renderer must not be able to (the browser
/// creates every buffer and passes the descriptor). Returns the descriptor or -1.
fn try_create_shared_memory() -> libc::c_int {
    // SAFETY: creates a private anonymous object (or fails); the caller closes it.
    unsafe {
        #[cfg(target_os = "linux")]
        let fd = libc::memfd_create(b"rh-test\0".as_ptr() as *const libc::c_char, libc::MFD_CLOEXEC);
        #[cfg(not(target_os = "linux"))]
        let fd = {
            let name = format!("/rh.t.{}\0", std::process::id());
            let fd = libc::shm_open(name.as_ptr() as *const libc::c_char, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600);
            if fd >= 0 {
                libc::shm_unlink(name.as_ptr() as *const libc::c_char);
            }
            fd
        };
        fd
    }
}

/// A shared-memory buffer made before entering the sandbox (the browser's
/// role) still maps and works inside it.
fn shared_buffer(fd: libc::c_int) {
    // SAFETY: maps and unmaps a private test buffer.
    unsafe {
        let p = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
        assert_ne!(p, libc::MAP_FAILED, "mmap shared: {}", std::io::Error::last_os_error());
        *(p as *mut u8) = 7;
        assert_eq!(*(p as *const u8), 7);
        libc::munmap(p, 4096);
        libc::close(fd);
    }
}

/// JIT-style executable memory the way crates/jit maps it.
fn jit_memory() {
    // SAFETY: maps, fills and protects a private page; never executed.
    unsafe {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            extern "C" {
                fn pthread_jit_write_protect_np(enabled: libc::c_int);
            }
            let p = libc::mmap(
                std::ptr::null_mut(),
                16384,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED, "MAP_JIT mmap: {}", std::io::Error::last_os_error());
            pthread_jit_write_protect_np(0);
            std::ptr::write_bytes(p as *mut u8, 0xc0, 16);
            pthread_jit_write_protect_np(1);
            libc::munmap(p, 16384);
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            let p = libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED, "mmap RW: {}", std::io::Error::last_os_error());
            std::ptr::write_bytes(p as *mut u8, 0xc3, 16);
            assert_eq!(libc::mprotect(p, 4096, libc::PROT_READ | libc::PROT_EXEC), 0, "mprotect RX");
            libc::munmap(p, 4096);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_only_checks() {
    // SAFETY: raw calls that the filter must reject; none has side effects if it fails.
    unsafe {
        let rwx = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
        let p = libc::mmap(std::ptr::null_mut(), 4096, rwx, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
        assert_eq!(p, libc::MAP_FAILED, "mmap RWX must fail");
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));

        let q = libc::mmap(std::ptr::null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
        assert_ne!(q, libc::MAP_FAILED);
        assert_eq!(libc::mprotect(q, 4096, rwx), -1, "mprotect RWX must fail");
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        libc::munmap(q, 4096);

        assert_eq!(libc::syscall(libc::SYS_socket, libc::AF_INET, libc::SOCK_STREAM, 0), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        assert_eq!(libc::kill(1, 0), -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
    }
}

#[cfg(not(target_os = "linux"))]
fn linux_only_checks() {}

fn child_enforced() {
    let port: u16 = std::env::var("RH_SANDBOX_TEST_PORT").unwrap().parse().unwrap();
    let file = std::env::var("RH_SANDBOX_TEST_FILE").unwrap();
    let dir = std::env::temp_dir();

    // Prepared before entering: a socketpair, a pipe to pass over it, an open file.
    let (a, b) = UnixStream::pair().unwrap();
    let mut pipefds = [0 as RawFd; 2];
    // SAFETY: pipe writes two descriptors into the array.
    assert_eq!(unsafe { libc::pipe(pipefds.as_mut_ptr()) }, 0);
    let mut early_file = File::open(&file).unwrap();
    let mut seed = [0u8; 16];
    random_bytes(&mut seed).unwrap();
    let shared = try_create_shared_memory();
    assert!(shared >= 0, "shared memory create before the sandbox: {}", std::io::Error::last_os_error());
    // SAFETY: sizing the object we just created.
    assert_eq!(unsafe { libc::ftruncate(shared, 4096) }, 0);

    match enter_renderer_sandbox() {
        Ok(Status::Applied { layers }) => println!("layers: {layers:?}"),
        other => panic!("sandbox not applied: {other:?}"),
    }

    // Files, directories, sockets, processes: all refused.
    assert!(File::open(&file).is_err(), "open existing file");
    assert!(File::create(dir.join("rh-sandbox-new")).is_err(), "create file");
    assert!(std::fs::read_dir("/").is_err(), "read_dir");
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "tcp connect");
    assert!(UdpSocket::bind("127.0.0.1:0").is_err(), "udp bind");
    assert!(UnixStream::connect("/tmp/rh-sandbox-no-such.sock").is_err(), "unix connect");
    assert!(Command::new("/bin/true").spawn().is_err(), "spawn");
    linux_only_checks();

    // An already open file still reads.
    let mut s = String::new();
    early_file.read_to_string(&mut s).unwrap();
    assert_eq!(s, "secret");

    // Threads work.
    assert_eq!(std::thread::spawn(|| 40 + 2).join().unwrap(), 42);
    let named = std::thread::Builder::new().name("rh-test".into()).spawn(|| 1).unwrap();
    assert_eq!(named.join().unwrap(), 1);

    // Clocks and CPU count (sysctl on macOS, sched_getaffinity on Linux).
    let _ = std::time::Instant::now().elapsed();
    assert!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).is_ok());
    assert!(std::thread::available_parallelism().map(|n| n.get() >= 1).unwrap_or(true));

    // JIT-style memory, shared memory, randomness.
    jit_memory();
    shared_buffer(shared);
    let late = try_create_shared_memory();
    assert!(late < 0, "creating shared memory must fail inside the sandbox");
    let mut r = [0u8; 300];
    random_bytes(&mut r).unwrap();
    assert!(r.iter().any(|b| *b != 0));
    assert_ne!(&r[..16], &seed[..]);

    // The pre-made socketpair carries data and a descriptor.
    let (mut a, mut b) = (a, b);
    a.write_all(b"ping").unwrap();
    let mut got = [0u8; 4];
    b.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"ping");
    send_fd(a.as_raw_fd(), pipefds[0]);
    let received = recv_fd(b.as_raw_fd());
    // SAFETY: both ends are descriptors this process owns.
    let (mut rd, mut wr) = unsafe { (File::from_raw_fd(received), File::from_raw_fd(pipefds[1])) };
    wr.write_all(b"via fd").unwrap();
    let mut got = [0u8; 6];
    rd.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"via fd");

    // A panic is caught; backtrace capture (RUST_BACKTRACE=1) must not crash.
    let caught = std::panic::catch_unwind(|| {
        panic!("expected test panic");
    });
    assert!(caught.is_err());

    println!("child done");
}

#[test]
fn sandbox_enforced() {
    if let Some(mode) = child_mode() {
        assert_eq!(mode, "enforced");
        child_enforced();
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let file = temp_file("enforced");
    let out = run_child(
        "sandbox_enforced",
        "enforced",
        &[("RH_SANDBOX_TEST_PORT", port.to_string()), ("RH_SANDBOX_TEST_FILE", file.display().to_string())],
    );
    let _ = std::fs::remove_file(&file);
    assert_child_ok(&out);
    assert!(String::from_utf8_lossy(&out.stdout).contains("child done"));
}

#[test]
fn sandbox_disabled_by_env() {
    if let Some(mode) = child_mode() {
        assert_eq!(mode, "disabled");
        let file = std::env::var("RH_SANDBOX_TEST_FILE").unwrap();
        assert_eq!(enter_renderer_sandbox(), Ok(Status::Disabled("RH_SANDBOX=0")));
        assert_eq!(std::fs::read(&file).unwrap(), b"secret");
        println!("child done");
        return;
    }
    let file = temp_file("disabled");
    let out = run_child(
        "sandbox_disabled_by_env",
        "disabled",
        &[("RH_SANDBOX", "0".into()), ("RH_SANDBOX_TEST_FILE", file.display().to_string())],
    );
    let _ = std::fs::remove_file(&file);
    assert_child_ok(&out);
}

#[test]
fn random_bytes_works_outside_the_sandbox() {
    if child_mode().is_some() {
        return;
    }
    let mut a = [0u8; 600];
    let mut b = [0u8; 600];
    random_bytes(&mut a).unwrap();
    random_bytes(&mut b).unwrap();
    assert_ne!(a, b);
    random_bytes(&mut []).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn strict_mode_kills_on_forbidden_syscall() {
    use std::os::unix::process::ExitStatusExt;
    if let Some(mode) = child_mode() {
        assert_eq!(mode, "strict");
        match enter_renderer_sandbox() {
            Ok(Status::Applied { .. }) => {}
            other => panic!("sandbox not applied: {other:?}"),
        }
        // SAFETY: the filter kills the process before this syscall runs.
        unsafe { libc::syscall(libc::SYS_socket, libc::AF_INET, libc::SOCK_STREAM, 0) };
        // Not reached.
        std::process::exit(0);
    }
    let out = run_child("strict_mode_kills_on_forbidden_syscall", "strict", &[("RH_SANDBOX_STRICT", "1".into())]);
    assert_eq!(out.status.signal(), Some(libc::SIGSYS), "status {:?}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
}
