//! Disposable classic-script syntax check for opaque responses. The child
//! never starts a renderer worker, JS realm or browser RPC client.

#[cfg(not(test))]
use super::child::renderer_command;
#[cfg(unix)]
use super::child::spawn_with_channel;
use super::transport::{Channel, Message, MAX_PAYLOAD};
use super::OwnedFd;
use std::io;
use std::process::Command;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::process::Child;
#[cfg(windows)]
use super::child::Child;

pub(crate) const MAX_BYTES: usize = rabbithole_engine::net::orb::MAX_SCRIPT_BYTES;
const MAX_ENCODING: usize = 64;
const NO_ENCODING: u8 = u8::MAX;
const _: () = assert!(1 + MAX_ENCODING + MAX_BYTES <= MAX_PAYLOAD);

// Dedicated transport kinds, outside the renderer protocol.
pub(super) const START: u8 = 64;
const READY: u8 = 65;
const INPUT: u8 = 66;
const RESULT: u8 = 67;

#[cfg(target_os = "linux")]
const ATTESTATION: &[u8] = b"no_new_privs+seccomp";
#[cfg(target_os = "macos")]
const ATTESTATION: &[u8] = b"seatbelt";
#[cfg(windows)]
const ATTESTATION: &[u8] = b"restricted token+LPAC+job+Win32k lockdown+no dynamic code+memory cap";

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHECKS: usize = 2;
static ACTIVE: Mutex<usize> = Mutex::new(0);
static AVAILABLE: Condvar = Condvar::new();

struct Permit;

impl Permit {
    fn acquire(deadline: Instant) -> Option<Arc<Self>> {
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (mut active, _) = AVAILABLE.wait_timeout_while(active, remaining, |n| *n >= MAX_CHECKS)
            .unwrap_or_else(|e| e.into_inner());
        if *active >= MAX_CHECKS || Instant::now() >= deadline { return None; }
        *active += 1;
        Some(Arc::new(Self))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        AVAILABLE.notify_all();
    }
}

/// Verify an entire ambiguous response. Startup, I/O, sandbox or parser
/// failure is a negative result. One deadline covers admission, launch,
/// IPC, parsing and child exit.
pub(crate) fn validates_script(bytes: &[u8], encoding: Option<&str>) -> bool {
    if bytes.len() > MAX_BYTES || encoding.is_some_and(|label| label.len() > MAX_ENCODING) {
        return false;
    }
    let deadline = Instant::now() + TIMEOUT;
    let Some(permit) = Permit::acquire(deadline) else { return false };
    let label = encoding.unwrap_or_default();
    let mut payload = Vec::with_capacity(1 + label.len() + bytes.len());
    payload.push(encoding.map_or(NO_ENCODING, |label| label.len() as u8));
    payload.extend_from_slice(label.as_bytes());
    payload.extend_from_slice(bytes);

    let (result, verdict) = mpsc::channel();
    if thread::Builder::new().name("rabbithole-orb-supervisor".into()).spawn(move || {
        let valid = supervise(payload, deadline, permit).unwrap_or(false);
        let _ = result.send(valid);
    }).is_err() {
        return false;
    }
    verdict.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or(false)
}

struct Connection {
    channel: Arc<Channel>,
    /// Unix Channel::shutdown locks its writer. A duplicate lets us cancel
    /// even while that writer is blocked in a send to the child.
    #[cfg(unix)]
    cancel: UnixStream,
}

impl Connection {
    fn pair() -> io::Result<(Self, OwnedFd)> {
        #[cfg(unix)]
        {
            let (browser, child) = UnixStream::pair()?;
            let cancel = browser.try_clone()?;
            let channel = Arc::new(Channel::from_stream(browser)?);
            Ok((Self { channel, cancel }, child.into()))
        }
        #[cfg(windows)]
        {
            let (channel, child) = Channel::pair_for_child()?;
            Ok((Self { channel: Arc::new(channel) }, child))
        }
    }

    fn cancel(&self) {
        #[cfg(unix)]
        let _ = self.cancel.shutdown(std::net::Shutdown::Both);
        #[cfg(windows)]
        self.channel.shutdown();
    }
}

struct Session {
    connection: Connection,
    child: Child,
}

impl Session {
    fn exited_successfully(&mut self, deadline: Instant) -> bool {
        #[cfg(unix)]
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Err(_) => return false,
                Ok(None) => {}
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return false; }
            thread::sleep(remaining.min(Duration::from_millis(5)));
        }
        #[cfg(windows)]
        self.child.wait_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok_and(|status| status.is_some_and(|status| status.success()))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.connection.cancel();
        // Windows Child owns the kill-on-close job and AppContainer profile.
        // On Unix reap after killing, on the supervisor rather than the caller.
        #[cfg(unix)]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn supervise(payload: Vec<u8>, deadline: Instant, permit: Arc<Permit>) -> io::Result<bool> {
    let (connection, child_end) = Connection::pair()?;
    let command = parser_command()?;
    if Instant::now() >= deadline { return Ok(false); }
    #[cfg(unix)]
    let child = spawn_with_channel(command, child_end)?;
    #[cfg(windows)]
    let child = super::child::spawn_parser(command, child_end)?;
    let mut session = Session { connection, child };
    let channel = session.connection.channel.clone();
    // Keep the slot occupied until both cleanup and cancellation finish.
    let io_permit = permit.clone();
    let (result, verdict) = mpsc::channel();
    thread::Builder::new().name("rabbithole-orb-ipc".into()).spawn(move || {
        let _permit = io_permit;
        let valid = exchange(&channel, &payload, deadline);
        let _ = result.send(valid);
    })?;
    let valid = verdict.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap_or(false);
    Ok(valid && session.exited_successfully(deadline))
}

fn parser_command() -> io::Result<Command> {
    #[cfg(not(test))]
    let command = renderer_command()?;
    #[cfg(test)]
    let command = {
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["gui::ipc::orb_parser::tests::parser_entry", "--exact", "--nocapture", "--test-threads=1"]);
        command
    };
    if command.get_program() != std::env::current_exe()?.as_os_str() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    let command = configure_unix_command(command)?;
    #[cfg(test)]
    let command = {
        let mut command = command;
        command.env("RH_IPC_TEST_ORB_PARSER", "1");
        command
    };
    Ok(command)
}

#[cfg(unix)]
fn configure_unix_command(mut command: Command) -> io::Result<Command> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    command.env_clear().current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for name in ["RH_SANDBOX", "RH_SANDBOX_STRICT"] {
        if let Some(value) = std::env::var_os(name) { command.env(name, value); }
    }
    #[cfg(target_os = "macos")]
    command.env("RH_SANDBOX_VIDEOTOOLBOX", "0");

    // SAFETY: sysconf has no pointer arguments. In the child only mark
    // descriptors close-on-exec. spawn_with_channel then puts IPC on fd 3.
    let max_fd = i32::try_from(unsafe { libc::sysconf(libc::_SC_OPEN_MAX) })
        .ok().filter(|n| *n >= 4).ok_or(io::ErrorKind::Unsupported)?;
    // SAFETY: the pre-exec closure only uses async-signal-safe syscalls.
    unsafe {
        command.pre_exec(move || {
            #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
            if libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) == 0 {
                return Ok(());
            }
            for fd in 4..max_fd {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) { return Err(error); }
                } else if flags & libc::FD_CLOEXEC == 0 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(command)
}

fn exchange(channel: &Channel, payload: &[u8], deadline: Instant) -> bool {
    if Instant::now() >= deadline || channel.send(START, &[], &[]).is_err() { return false; }
    let Ok(Some(ready)) = channel.recv() else { return false };
    if ready.kind != READY || !ready.fds.is_empty() || ready.payload != ATTESTATION {
        return false;
    }
    if Instant::now() >= deadline || channel.send(INPUT, payload, &[]).is_err() { return false; }
    matches!(channel.recv(), Ok(Some(message)) if message.kind == RESULT && message.fds.is_empty() && message.payload == [1])
}

pub(super) fn run(channel: Channel, start: Message) -> i32 {
    if start.kind != START || !start.fds.is_empty() || !start.payload.is_empty() { return 3; }
    rabbithole_net::transport::forbid_direct_network();
    if !enter_sandbox() { return super::renderer::EXIT_SANDBOX; }
    if channel.send(READY, ATTESTATION, &[]).is_err() { return 3; }
    let Ok(Some(input)) = channel.recv() else { return 3 };
    if input.kind != INPUT || !input.fds.is_empty() { return 3; }
    let Some((bytes, encoding)) = unpack(&input.payload) else { return 3 };
    let accepted = is_script(bytes, encoding);
    if channel.send(RESULT, &[u8::from(accepted)], &[]).is_err() { return 3; }
    0
}

fn enter_sandbox() -> bool {
    #[cfg(windows)]
    return super::child::check_parser_sandbox().is_ok();
    #[cfg(unix)]
    {
        // Avoid retaining the source in a core dump after a parser crash.
        let no_core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let mut cpu = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: both limit structures live through these calls. The CPU
        // limit can only decrease and also applies if the supervisor exits.
        unsafe {
            if libc::setrlimit(libc::RLIMIT_CORE, &no_core) != 0 || libc::getrlimit(libc::RLIMIT_CPU, &mut cpu) != 0 {
                return false;
            }
            cpu.rlim_max = cpu.rlim_max.min(TIMEOUT.as_secs() as libc::rlim_t);
            cpu.rlim_cur = cpu.rlim_cur.min(cpu.rlim_max);
            if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 { return false; }
        }
        let Ok(rabbithole_sandbox::Status::Applied { layers }) = rabbithole_sandbox::enter_renderer_sandbox() else { return false };
        #[cfg(target_os = "linux")]
        return layers.contains(&"no_new_privs") && (layers.contains(&"seccomp") || layers.contains(&"seccomp-strict"));
        #[cfg(target_os = "macos")]
        return layers.contains(&"seatbelt");
    }
}

fn unpack(payload: &[u8]) -> Option<(&[u8], Option<&str>)> {
    let (&tag, payload) = payload.split_first()?;
    let (bytes, encoding) = if tag == NO_ENCODING {
        (payload, None)
    } else {
        let len = tag as usize;
        if len > MAX_ENCODING { return None; }
        (payload.get(len..)?, Some(std::str::from_utf8(payload.get(..len)?).ok()?))
    };
    (bytes.len() <= MAX_BYTES).then_some((bytes, encoding))
}

fn is_script(bytes: &[u8], encoding: Option<&str>) -> bool {
    use serde::de::IgnoredAny;
    if serde_json::from_slice::<IgnoredAny>(bytes).is_ok() { return false; }
    // Decode the same way as the classic script loader, with the BOM taking
    // priority over the supplied label. Reject JSON in either representation.
    let source = rabbithole_net::decode_script(bytes, encoding, None);
    if source.as_bytes() != bytes && serde_json::from_str::<IgnoredAny>(&source).is_ok() { return false; }

    use rabbithole_js::parser::{parse_program, skips_bodies, validate_program};
    // Large scripts can use a lazy parse. The eager entry point checks
    // every function body and its early errors before issuing a verdict.
    if skips_bodies(source.len()) {
        validate_program(&source, false).is_ok()
    } else {
        parse_program(&source, false).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_entry() {
        if std::env::var("RH_IPC_TEST_ORB_PARSER").as_deref() == Ok("1") {
            std::process::exit(super::super::renderer::run());
        }
    }

    #[test]
    #[cfg(any(target_os = "macos", windows, all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
    fn parser_process_returns_a_sandboxed_syntax_verdict() {
        #[cfg(unix)]
        if std::env::var("RH_SANDBOX").as_deref() == Ok("0") {
            assert!(!validates_script(b"let allowed = true;", None));
            return;
        }
        assert!(validates_script(b"throw new Error('never executed');", None));
        assert!(!validates_script(b"[1, 2]", None));
    }

    #[test]
    fn classic_script_check_rejects_json_modules_and_early_errors() {
        for source in ["var count = 0;", "throw new Error('never executed');", "[1];", "// comment\n"] {
            assert!(is_script(source.as_bytes(), None));
        }
        for source in [r#"{"test": 5}"#, "null", "[1]", "1e1000", r#""\uD800""#,
            "export {};", "let a; let a;", "function f( {", "<p>document</p>"] {
            assert!(!is_script(source.as_bytes(), None));
        }
        let large = format!("function outer() {{ let n; let n; }}{}", " ".repeat(20_000));
        assert!(!is_script(large.as_bytes(), None));
    }

    #[test]
    fn complete_syntax_required_for_nested_scripts_at_eager_and_lazy_sizes() {
        for padding in [0, 20_000] {
            for depth in [1, 2, 8, 24] {
                let mut source = " ".repeat(padding);
                source.push_str(&"function outer() {".repeat(depth));
                source.push_str("let result = ['value', 2, null];");
                for _ in 0..depth {
                    assert!(!is_script(source.as_bytes(), None));
                    source.push('}');
                }
                assert!(is_script(source.as_bytes(), None));
                // Plain JSON can itself parse as a classic program.
                let array = format!("{}{}true{}", " ".repeat(padding), "[".repeat(depth), "]".repeat(depth));
                assert!(!is_script(array.as_bytes(), None));
                assert!(is_script(format!("let array = {array};").as_bytes(), None));
            }
        }
    }

    #[test]
    fn classic_script_check_uses_bom_and_charset() {
        let utf16 = |source: &str| {
            let mut bytes = vec![0xff, 0xfe];
            bytes.extend(source.encode_utf16().flat_map(u16::to_le_bytes));
            bytes
        };
        assert!(is_script(&utf16("let count = 0;"), Some("utf-8")));
        assert!(!is_script(&utf16("[1]"), Some("utf-8")));
        assert!(!is_script(b"[1]", Some("utf-16le")));
        assert!(is_script(b"let price = '\x80';", Some("windows-1252")));
    }

    #[test]
    fn malformed_attestation_never_releases_the_body() {
        let (browser, child) = Channel::pair().unwrap();
        thread::scope(|scope| {
            let exchange = scope.spawn(move || exchange(&browser, b"input", Instant::now() + TIMEOUT));
            let start = child.recv().unwrap().unwrap();
            assert_eq!(start.kind, START);
            assert!(start.payload.is_empty());
            child.send(READY, b"no attestation", &[]).unwrap();
            assert!(!exchange.join().unwrap());
            assert!(child.recv().unwrap().is_none());
        });
    }

    #[test]
    fn input_is_bounded_and_encoding_is_checked() {
        assert_eq!(unpack(b"\xffx"), Some((&b"x"[..], None)));
        assert_eq!(unpack(b"\x05utf-8x"), Some((&b"x"[..], Some("utf-8"))));
        assert!(unpack(b"\x02\xff\xffx").is_none());
        assert!(unpack(b"\x05utf").is_none());
        let mut oversized = vec![0; MAX_BYTES + 2];
        oversized[0] = NO_ENCODING;
        assert!(unpack(&oversized).is_none());
    }
}
