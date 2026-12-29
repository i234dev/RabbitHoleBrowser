//! Crash capture on Android (built only for `target_os = "android"`):
//! the panic hook, the native signal handlers, Android's own process-exit
//! records and the system clipboard. The platform-independent parts (ring
//! buffer, report format, crash directory) are in `crash.rs`.
//!
//! The signal handler only uses async-signal-safe calls (`open`, `write`,
//! `time`, `gettid`, `sigaction`, `tgkill`) and stack buffers; everything
//! it prints was pre-formatted at install time or is read from statics.

use std::ffi::{c_int, c_void, CStr};
use std::mem::MaybeUninit;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use jni::objects::{JByteArray, JObject, JString};
use jni::refs::Reference as _;
use jni::sys::jobject;
use jni::{jni_sig, jni_str, JValue, JavaVM};
use winit::platform::android::activity::AndroidApp;

use super::crash::{self, FixedBuf, Report, StaticBuf};

const FATAL_SIGNALS: [c_int; 6] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT, libc::SIGTRAP];

static DIR_PATH: StaticBuf<400> = StaticBuf::new();
static DEVICE: StaticBuf<768> = StaticBuf::new();
static LIB_BASE: AtomicUsize = AtomicUsize::new(0);
static FALLBACK_FD: AtomicI32 = AtomicI32::new(-1);
static IN_HANDLER: AtomicBool = AtomicBool::new(false);

struct Prev(std::cell::UnsafeCell<[MaybeUninit<libc::sigaction>; 32]>);
// SAFETY: written once at install time, read by the handler.
unsafe impl Sync for Prev {}
const ZERO_ACTION: MaybeUninit<libc::sigaction> = MaybeUninit::zeroed();
static PREV: Prev = Prev(std::cell::UnsafeCell::new([ZERO_ACTION; 32]));

// ------------------------------------------------------------ device info

fn system_property(name: &CStr) -> String {
    let mut buf = [0 as libc::c_char; 92];
    // SAFETY: the buffer is PROP_VALUE_MAX (92) bytes.
    let n = unsafe { libc::__system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return String::new();
    }
    // SAFETY: NUL-terminated by the call.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// `Android 14 (SDK 34), Maker Model, fingerprint ...`.
pub fn device_info() -> String {
    static INFO: OnceLock<String> = OnceLock::new();
    INFO.get_or_init(|| {
        format!(
            "Android {} (SDK {}), {} {}, fingerprint {}",
            system_property(c"ro.build.version.release"),
            system_property(c"ro.build.version.sdk"),
            system_property(c"ro.product.manufacturer"),
            system_property(c"ro.product.model"),
            system_property(c"ro.build.fingerprint")
        )
    })
    .clone()
}

// ---------------------------------------------------------------- install

/// Set up crash capture: directory, static strings, panic hook, signal
/// stack and handlers. Call early in `android_main`.
pub fn install(data_dir: &Path, last_panic: &'static Mutex<Option<String>>) {
    let dir = data_dir.join("crashes");
    crash::set_global_dir(dir.clone());
    DIR_PATH.set(&dir.to_string_lossy());
    let device = device_info();
    DEVICE.set(&device);
    crash::set_device(&device);
    install_panic_hook(last_panic);
    unsafe {
        LIB_BASE.store(lib_base(), Ordering::Relaxed);
        let path = format!("{}/native-fallback.txt\0", dir.display());
        let fd = libc::open(path.as_ptr().cast(), libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_CLOEXEC, 0o600 as libc::c_uint);
        FALLBACK_FD.store(fd, Ordering::Relaxed);
        install_signal_stack();
        for sig in FATAL_SIGNALS {
            let mut act: libc::sigaction = std::mem::zeroed();
            act.sa_sigaction = handler as *const () as usize;
            act.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut act.sa_mask);
            let old = (*PREV.0.get())[sig as usize].as_mut_ptr();
            libc::sigaction(sig, &act, old);
        }
    }
    log::info!("crash capture installed (dir {}, lib base {:#x})", dir.display(), LIB_BASE.load(Ordering::Relaxed));
}

unsafe fn lib_base() -> usize {
    let mut info: libc::Dl_info = std::mem::zeroed();
    if libc::dladdr(install as *const c_void, &mut info) != 0 {
        info.dli_fbase as usize
    } else {
        0
    }
}

/// The UI thread (android-activity's) has no signal stack: give it one.
unsafe fn install_signal_stack() {
    const SIZE: usize = 64 << 10;
    let stack = Box::leak(vec![0u8; SIZE].into_boxed_slice());
    let ss = libc::stack_t { ss_sp: stack.as_mut_ptr().cast(), ss_flags: 0, ss_size: SIZE };
    libc::sigaltstack(&ss, std::ptr::null_mut());
}

// ----------------------------------------------------------- signal handler

struct Out {
    fd: c_int,
    buf: FixedBuf<1024>,
}

impl Out {
    fn flush(&mut self) {
        let b = self.buf.as_bytes();
        let mut off = 0;
        while off < b.len() {
            // SAFETY: plain write(2) of an initialised slice.
            let n = unsafe { libc::write(self.fd, b[off..].as_ptr().cast(), b.len() - off) };
            if n <= 0 {
                break;
            }
            off += n as usize;
        }
        self.buf.clear();
    }
    fn room(&mut self, n: usize) {
        if self.buf.len() + n > 1024 {
            self.flush();
        }
    }
    fn s(&mut self, t: &[u8]) {
        self.room(t.len());
        self.buf.push_bytes(t);
    }
    fn dec(&mut self, n: u64) {
        self.room(20);
        self.buf.push_dec(n);
    }
    fn hex(&mut self, n: u64) {
        self.room(18);
        self.buf.push_hex(n);
    }
    /// `0x... (lib+0x...)` for an address inside the library.
    fn addr(&mut self, a: u64) {
        self.hex(a);
        let base = LIB_BASE.load(Ordering::Relaxed) as u64;
        if base != 0 && a >= base && a - base < (1 << 28) {
            self.s(b" (lib+");
            self.hex(a - base);
            self.s(b")");
        }
    }
}

unsafe extern "C" fn handler(sig: c_int, info: *mut libc::siginfo_t, ctx: *mut c_void) {
    if !crash::private_window() && !IN_HANDLER.swap(true, Ordering::SeqCst) {
        write_native_report(sig, info, ctx);
    }
    chain(sig, info, ctx);
}

unsafe fn write_native_report(sig: c_int, info: *mut libc::siginfo_t, ctx: *mut c_void) {
    let now = libc::time(std::ptr::null_mut()) as u64;
    let mut path = FixedBuf::<512>::new();
    path.push_bytes(DIR_PATH.bytes());
    path.push_bytes(b"/crash-");
    path.push_dec(now);
    path.push_bytes(b"-native.txt\0");
    let mut fd = libc::open(path.as_bytes().as_ptr().cast(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600 as libc::c_uint);
    if fd < 0 {
        fd = FALLBACK_FD.load(Ordering::Relaxed);
    }
    if fd < 0 {
        return;
    }
    let mut o = Out { fd, buf: FixedBuf::new() };
    o.s(b"RabbitHole crash report\nkind: signal\ntime: unix ");
    o.dec(now);
    o.s(b"\nsignal: ");
    o.dec(sig as u64);
    o.s(b" ");
    o.s(crash::signal_name(sig).as_bytes());
    if !info.is_null() {
        let code = (*info).si_code;
        o.s(b"\nsi_code: ");
        if code < 0 {
            o.s(b"-");
        }
        o.dec(code.unsigned_abs() as u64);
        o.s(b"\nfault address: ");
        o.hex((*info).si_addr() as usize as u64);
    }
    o.s(b"\nversion: ");
    o.s(crash::VERSION.as_bytes());
    o.s(b" (");
    o.s(crash::revision().as_bytes());
    o.s(b")\ndevice: ");
    o.s(DEVICE.bytes());
    o.s(b"\nthread id: ");
    o.dec(libc::gettid() as u64);
    o.s(b"\nlib base: ");
    o.hex(LIB_BASE.load(Ordering::Relaxed) as u64);
    o.s(b"\n");
    let (pc, lr, sp, fp) = registers(ctx);
    o.s(b"\n--- registers ---\npc ");
    o.addr(pc);
    o.s(b"\nlr ");
    o.addr(lr);
    o.s(b"\nsp ");
    o.hex(sp);
    o.s(b"\nfp ");
    o.hex(fp);
    o.s(b"\n\n--- frames ---\n");
    let mut frames = [0usize; 48];
    let n = crash::walk_frames(fp as usize, sp as usize, &mut frames);
    for f in &frames[..n] {
        o.s(b"pc ");
        o.addr(*f as u64);
        o.s(b"\n");
    }
    o.s(b"\n--- current url ---\n");
    o.s(crash::current_url_buf().bytes());
    o.s(b"\n\n--- events (oldest first) ---\n");
    crash::ring().for_each_raw(|e| {
        o.s(e);
        o.s(b"\n");
    });
    o.flush();
    if fd != FALLBACK_FD.load(Ordering::Relaxed) {
        libc::close(fd);
    }
}

#[cfg(target_arch = "aarch64")]
unsafe fn registers(ctx: *mut c_void) -> (u64, u64, u64, u64) {
    if ctx.is_null() {
        return (0, 0, 0, 0);
    }
    let uc = ctx as *const libc::ucontext_t;
    let mc = &(*uc).uc_mcontext;
    (mc.pc, mc.regs[30], mc.sp, mc.regs[29])
}

#[cfg(not(target_arch = "aarch64"))]
unsafe fn registers(_ctx: *mut c_void) -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

/// Hand the signal to whoever was installed before us (debuggerd).
unsafe fn chain(sig: c_int, info: *mut libc::siginfo_t, ctx: *mut c_void) {
    let idx = sig as usize;
    if idx >= 32 {
        return;
    }
    let prev = (*PREV.0.get())[idx].assume_init_ref();
    libc::sigaction(sig, prev, std::ptr::null_mut());
    let h = prev.sa_sigaction;
    if h == libc::SIG_IGN {
        return;
    }
    if h == libc::SIG_DFL {
        let pid = libc::getpid();
        let tid = libc::gettid();
        libc::syscall(libc::SYS_tgkill, pid as libc::c_long, tid as libc::c_long, sig as libc::c_long);
        return;
    }
    if prev.sa_flags & libc::SA_SIGINFO != 0 {
        let f: unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = std::mem::transmute(h);
        f(sig, info, ctx);
    } else {
        let f: unsafe extern "C" fn(c_int) = std::mem::transmute(h);
        f(sig);
    }
}

// --------------------------------------------------------------- panic hook

#[cfg(target_arch = "aarch64")]
fn current_frame() -> (usize, usize) {
    let (fp, sp): (usize, usize);
    // SAFETY: reads two registers.
    unsafe { std::arch::asm!("mov {}, x29", "mov {}, sp", out(reg) fp, out(reg) sp, options(nomem, nostack, preserves_flags)) };
    (fp, sp)
}

#[cfg(not(target_arch = "aarch64"))]
fn current_frame() -> (usize, usize) {
    (0, 0)
}

fn frame_lines(fp: usize, sp: usize) -> Vec<String> {
    let mut frames = [0usize; 48];
    // SAFETY: registers of this thread.
    let n = unsafe { crash::walk_frames(fp, sp, &mut frames) };
    let base = LIB_BASE.load(Ordering::Relaxed);
    frames[..n]
        .iter()
        .map(|&pc| if base != 0 && pc >= base && pc - base < (1 << 28) { format!("pc {pc:#x} librabbithole.so+{:#x}", pc - base) } else { format!("pc {pc:#x}") })
        .collect()
}

/// Thread name as used for the stored panic reports.
pub fn thread_label() -> String {
    std::thread::current().name().unwrap_or("unnamed").to_string()
}

/// Log a long text to logcat in chunks (logcat cuts ~4 KB per message).
pub fn log_chunks(text: &str) {
    let mut chunk = String::new();
    for line in text.lines() {
        if chunk.len() + line.len() + 1 > 3000 {
            log::error!("{chunk}");
            chunk.clear();
        }
        chunk.push_str(line);
        chunk.push('\n');
    }
    if !chunk.is_empty() {
        log::error!("{chunk}");
    }
}

fn install_panic_hook(last_panic: &'static Mutex<Option<String>>) {
    std::panic::set_hook(Box::new(move |info| {
        if crash::private_window() { return; }
        let (fp, sp) = current_frame();
        let thread = thread_label();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(non-string panic)".into());
        let location = info.location().map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())).unwrap_or_default();
        let msg = format!("thread '{thread}' panicked at {location}:\n{payload}");
        if let Ok(mut g) = last_panic.lock() {
            *g = Some(msg.clone());
        }
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let frames = frame_lines(fp, sp);
        let events = crash::ring().snapshot();
        let urls = {
            let mut u = crash::tab_urls();
            if u.is_empty() {
                u.push(crash::current_url_buf().to_string_lossy());
            }
            u
        };
        let report = crash::format_report(&Report {
            kind: "panic",
            unix_secs: crash::unix_now(),
            version: crash::VERSION,
            revision: crash::revision(),
            device: &device_info(),
            thread: &thread,
            message: &payload,
            location: &location,
            backtrace: &backtrace,
            frames: &frames,
            memory: &crash::memory_line(),
            urls: &urls,
            events: &events,
        });
        // Keep navigation history inside the profile, out of Android logs.
        if !crate::lab::enabled() {
            log::error!("Browser panic. See the local crash report.");
        } else {
            log_chunks(&report);
        }
        crash::store_panic_report(&thread, &report);
        if let Some(dir) = crash::global_dir() {
            let _ = std::fs::write(dir.panic_last_path(), &report);
        }
    }));
}

/// The UI thread's panic was fatal: save its report as a crash.
pub fn promote_panic(thread: &str) -> bool {
    let Some(dir) = crash::global_dir() else { return false };
    let text = crash::panic_report_of(thread).unwrap_or_else(|| "RabbitHole crash report\nkind: panic\n(no stored report)\n".into());
    let saved = dir.write_report(&format!("crash-{}-panic.txt", crash::utc_stamp(crash::unix_now())), &text, false);
    if saved {
        let _ = std::fs::remove_file(dir.panic_last_path());
    }
    saved
}

// ------------------------------------------------------ persisted events

struct Persisted {
    at: Instant,
    count: usize,
    mem_checked: Instant,
    hwm_kb: u64,
}

static LAST_PERSIST: Mutex<Option<Persisted>> = Mutex::new(None);

/// Peak-memory growth that is worth a new write without new events.
const HWM_STEP_KB: u64 = 16 * 1024;

/// Write `events-last.txt` when new events exist and 3 s passed since the
/// last write (or `force`), or when VmHWM grew by 16 MB (checked at most
/// every 10 s) so the last memory figures are on disk after a kill. Cheap
/// enough for the UI loop.
pub fn persist_events(force: bool) {
    if crash::private_window() { return; }
    let count = crash::ring().count();
    let Ok(mut last) = LAST_PERSIST.try_lock() else { return };
    let mut memory = None;
    let due = match last.as_ref() {
        None => true,
        Some(p) if p.count != count => force || p.at.elapsed() >= Duration::from_secs(3),
        Some(p) if p.mem_checked.elapsed() >= Duration::from_secs(10) => {
            let line = crash::memory_line();
            let grew = crash::hwm_kb(&line).is_some_and(|h| h >= p.hwm_kb + HWM_STEP_KB);
            memory = Some(line);
            grew
        }
        Some(_) => false,
    };
    if !due {
        if let (Some(p), Some(_)) = (last.as_mut(), memory) {
            p.mem_checked = Instant::now();
        }
        return;
    }
    let line = memory.unwrap_or_else(crash::memory_line);
    let now = Instant::now();
    *last = Some(Persisted { at: now, count, mem_checked: now, hwm_kb: crash::hwm_kb(&line).unwrap_or(0) });
    if let Some(dir) = crash::global_dir() {
        let _ = std::fs::write(dir.events_path(), crash::format_state(&line));
    }
}

/// When `persist_events` next has something to do.
pub fn persist_due() -> Option<Instant> {
    if crash::private_window() { return None; }
    let last = LAST_PERSIST.try_lock().ok()?;
    match &*last {
        Some(p) if p.count != crash::ring().count() => Some(p.at + Duration::from_secs(3)),
        _ => None,
    }
}

// ------------------------------------------------------------ start-up scan

/// On start: attach a panic that preceded a native crash to its report,
/// then judge how the previous run ended (session marker and Android's
/// process-exit records), write the reports and mark this session as
/// running.
pub fn startup_scan(app: &AndroidApp) {
    let Some(dir) = crash::global_dir() else { return };
    if let Some(name) = dir.attach_panic_to_native() {
        log::info!("crash: attached the last panic to {name}");
    }
    // Installing an update kills the running app without an exit record
    // the app can read before Android 11: a marker left by another build
    // is an update, not a crash.
    let stamp = package_stamp(app);
    // Same build label but a different versionCode / install time: the
    // package was reinstalled (`adb install -r`) or updated.
    let reinstalled = crash::package_changed(dir.package_stamp().as_deref(), stamp.as_deref());
    if let Some(s) = &stamp {
        dir.set_package_stamp(s);
    }
    let updated = reinstalled || dir.marker_build().is_some_and(|b| b != crash::version_label());
    crash::set_updated_since_last_run(updated);
    let marker = dir.take_marker();
    let marker = if updated {
        log::info!("crash: previous session was another build (app updated); not a crash");
        None
    } else {
        marker
    };
    let records = exit_records(app).unwrap_or_else(|e| {
        log::warn!("crash: process exit records unavailable: {e}");
        Vec::new()
    });
    for r in &records {
        log::info!("crash: exit record\n{}", crash::format_exit_record(r));
    }
    log::info!("crash: previous session marker {marker:?}, {} exit records", records.len());
    let state = std::fs::read_to_string(dir.events_path()).unwrap_or_default();
    let previous_pid = marker.as_ref().map(|m| m.pid);
    let mut unexpected = Vec::new();
    for name in crash::run_startup(dir, marker, &records, &state, updated) {
        log::info!("crash: start-up report {name}");
        if name.ends_with("-unexpected.txt") {
            unexpected.push(name);
        }
    }
    crash::mark_running(true);
    crash::recovery::begin();
    if let (Some(pid), false) = (previous_pid, unexpected.is_empty()) {
        complete_unexpected(app.clone(), pid, unexpected);
    }
}

/// A session that died with no captured crash and no exit record yet (a
/// kill, an ANR, a Java exception): add what the previous process logged and,
/// once Android has written it, its exit record.
fn complete_unexpected(app: AndroidApp, pid: i32, names: Vec<String>) {
    let _ = std::thread::Builder::new().name("crash-late".into()).spawn(move || {
        let Some(dir) = crash::global_dir() else { return };
        let log = previous_process_log(pid);
        for n in &names {
            dir.append(n, &crash::previous_log_text(&log, 200));
        }
        for wait in [5u64, 20, 60] {
            std::thread::sleep(Duration::from_secs(wait));
            let records = exit_records(&app).unwrap_or_default();
            if let Some(text) = crash::late_exit_text(&records, pid) {
                log::info!("crash: late exit record for pid {pid}");
                for n in &names {
                    dir.append(n, &text);
                }
                return;
            }
        }
        log::info!("crash: still no exit record for pid {pid}");
    });
}

/// The previous process's own lines in logcat (an app reads its own uid's
/// log): Java exceptions, aborts and allocator errors land there.
fn previous_process_log(pid: i32) -> String {
    let out = std::process::Command::new("logcat")
        .args(["-d", "-v", "threadtime", "-b", "main,system,crash", "--pid"])
        .arg(pid.to_string())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(e) => {
            log::warn!("crash: logcat unavailable: {e}");
            String::new()
        }
    }
}

pub(crate) fn jstr(env: &jni::Env, obj: JObject) -> String {
    if obj.is_null() {
        return String::new();
    }
    match env.cast_local::<JString>(obj) {
        Ok(s) => s.try_to_string(env).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// `versionCode:lastUpdateTime` of this package (changes on install/update).
fn package_stamp(app: &AndroidApp) -> Option<String> {
    // SAFETY: as in `exit_records`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    vm.attach_current_thread(|env| -> Result<String, jni::errors::Error> {
        // SAFETY: a global reference owned by android-activity; JObject has no Drop.
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let read = |env: &mut jni::Env| -> Result<String, jni::errors::Error> {
            let pkg = env.call_method(&activity, jni_str!("getPackageName"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            let pm = env.call_method(&activity, jni_str!("getPackageManager"), jni_sig!("()Landroid/content/pm/PackageManager;"), &[])?.l()?;
            let info = env
                .call_method(&pm, jni_str!("getPackageInfo"), jni_sig!("(Ljava/lang/String;I)Landroid/content/pm/PackageInfo;"), &[JValue::from(&pkg), JValue::Int(0)])?
                .l()?;
            let code = env.get_field(&info, jni_str!("versionCode"), jni_sig!("I"))?.i()?;
            let updated = env.get_field(&info, jni_str!("lastUpdateTime"), jni_sig!("J"))?.j()?;
            Ok(format!("{code}:{updated}"))
        };
        let r = read(env);
        if r.is_err() {
            let _ = env.exception_clear();
        }
        r
    })
    .map_err(|e| log::warn!("crash: package stamp unavailable: {e}"))
    .ok()
}

/// Android's exit records of this app's main process (SDK >= 30). All that
/// Android keeps are asked for: every closed tab adds a record for its
/// isolated renderer (`<package>:rendererN`, left out here), and a cap of 16
/// would let those hide the main process.
fn exit_records(app: &AndroidApp) -> Result<Vec<crash::ExitRecord>, String> {
    if AndroidApp::sdk_version() < 30 {
        return Ok(Vec::new());
    }
    // SAFETY: the VM pointer comes from android-activity and lives for the process.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    vm.attach_current_thread(|env| -> Result<Vec<crash::ExitRecord>, jni::errors::Error> {
        // SAFETY: a global reference owned by android-activity; JObject has no Drop.
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let pkg = env.call_method(&activity, jni_str!("getPackageName"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        let name: JObject = env.new_string("activity")?.into();
        let am = env.call_method(&activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::from(&name)])?.l()?;
        let list = env
            .call_method(&am, jni_str!("getHistoricalProcessExitReasons"), jni_sig!("(Ljava/lang/String;II)Ljava/util/List;"), &[JValue::from(&pkg), JValue::Int(0), JValue::Int(0)])?
            .l()?;
        let package = jstr(env, pkg);
        let size = env.call_method(&list, jni_str!("size"), jni_sig!("()I"), &[])?.i()?;
        let mut out = Vec::new();
        for i in 0..size {
            // A failing item ends the list but keeps what was read.
            match exit_record(env, &list, i, &package) {
                Ok(Some(r)) => out.push(r),
                Ok(None) => {}
                Err(e) => {
                    log::warn!("crash: exit record {i} unreadable: {e}");
                    break;
                }
            }
        }
        Ok(out)
    })
    .map_err(|e| e.to_string())
}

fn exit_record(env: &mut jni::Env, list: &JObject, i: i32, package: &str) -> Result<Option<crash::ExitRecord>, jni::errors::Error> {
    let item = env.call_method(list, jni_str!("get"), jni_sig!("(I)Ljava/lang/Object;"), &[JValue::Int(i)])?.l()?;
    let process = env.call_method(&item, jni_str!("getProcessName"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
    let process = jstr(env, process);
    if !process.is_empty() && process != package {
        return Ok(None);
    }
    let ts_ms = env.call_method(&item, jni_str!("getTimestamp"), jni_sig!("()J"), &[])?.j()?;
    let pid = env.call_method(&item, jni_str!("getPid"), jni_sig!("()I"), &[])?.i()?;
    let reason = env.call_method(&item, jni_str!("getReason"), jni_sig!("()I"), &[])?.i()?;
    let status = env.call_method(&item, jni_str!("getStatus"), jni_sig!("()I"), &[])?.i()?;
    let importance = env.call_method(&item, jni_str!("getImportance"), jni_sig!("()I"), &[])?.i()?;
    let pss_kb = env.call_method(&item, jni_str!("getPss"), jni_sig!("()J"), &[])?.j()?;
    let rss_kb = env.call_method(&item, jni_str!("getRss"), jni_sig!("()J"), &[])?.j()?;
    let desc = env.call_method(&item, jni_str!("getDescription"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
    let description = jstr(env, desc);
    let trace = (reason == 6).then(|| anr_trace(env, &item).unwrap_or_else(|e| format!("(unavailable: {e})")));
    Ok(Some(crash::ExitRecord { ts_ms, pid, reason, status, importance, pss_kb, rss_kb, description, trace }))
}

fn anr_trace(env: &mut jni::Env, info: &JObject) -> Result<String, jni::errors::Error> {
    let stream = env.call_method(info, jni_str!("getTraceInputStream"), jni_sig!("()Ljava/io/InputStream;"), &[])?.l()?;
    if stream.is_null() {
        return Ok("(no trace)".into());
    }
    let buf = JByteArray::new(env, 8192)?;
    let mut out = Vec::new();
    while out.len() < 64 << 10 {
        let n = env.call_method(&stream, jni_str!("read"), jni_sig!("([B)I"), &[JValue::from(&buf)])?.i()?;
        if n <= 0 {
            break;
        }
        let all = env.convert_byte_array(&buf)?;
        out.extend_from_slice(&all[..(n as usize).min(all.len())]);
    }
    let _ = env.call_method(&stream, jni_str!("close"), jni_sig!("()V"), &[]);
    Ok(String::from_utf8_lossy(&out).into_owned())
}

// ----------------------------------------------------------------- clipboard

/// Read the text on the Android system clipboard (None when empty or not text).
pub fn clipboard_get(app: &AndroidApp) -> Option<String> {
    // SAFETY: as in `exit_records`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<Option<String>, jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let name: JObject = env.new_string("clipboard")?.into();
        let cm = env.call_method(&activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::from(&name)])?.l()?;
        let clip = env.call_method(&cm, jni_str!("getPrimaryClip"), jni_sig!("()Landroid/content/ClipData;"), &[])?.l()?;
        if clip.is_null() {
            return Ok(None);
        }
        let count = env.call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?.i()?;
        if count < 1 {
            return Ok(None);
        }
        let item = env.call_method(&clip, jni_str!("getItemAt"), jni_sig!("(I)Landroid/content/ClipData$Item;"), &[JValue::Int(0)])?.l()?;
        let cs = env.call_method(&item, jni_str!("coerceToText"), jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"), &[JValue::from(&activity)])?.l()?;
        if cs.is_null() {
            return Ok(None);
        }
        let s = env.call_method(&cs, jni_str!("toString"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        Ok(Some(jstr(env, s)).filter(|t| !t.is_empty()))
    });
    match r {
        Ok(t) => t,
        Err(e) => {
            log::warn!("clipboard: read failed: {e}");
            None
        }
    }
}

/// Put `text` on the Android system clipboard. `private`: the system does not
/// show it, nor keep it in the history of the keyboard.
pub fn clipboard_set(app: &AndroidApp, text: &str, private: bool) -> bool {
    // SAFETY: as in `exit_records`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr() as jobject;
    let r = vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
        let activity = unsafe { JObject::from_raw(env, activity_ptr) };
        let name: JObject = env.new_string("clipboard")?.into();
        let cm = env.call_method(&activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::from(&name)])?.l()?;
        let label: JObject = env.new_string("RabbitHole")?.into();
        let body: JObject = env.new_string(text)?.into();
        let clip = env
            .call_static_method(
                jni_str!("android/content/ClipData"),
                jni_str!("newPlainText"),
                jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                &[JValue::from(&label), JValue::from(&body)],
            )?
            .l()?;
        if private {
            let extras = env.new_object(jni_str!("android/os/PersistableBundle"), jni_sig!("()V"), &[])?;
            let name: JObject = env.new_string("android.content.extra.IS_SENSITIVE")?.into();
            env.call_method(&extras, jni_str!("putBoolean"), jni_sig!("(Ljava/lang/String;Z)V"), &[JValue::from(&name), JValue::Bool(true)])?;
            let about = env.call_method(&clip, jni_str!("getDescription"), jni_sig!("()Landroid/content/ClipDescription;"), &[])?.l()?;
            env.call_method(&about, jni_str!("setExtras"), jni_sig!("(Landroid/os/PersistableBundle;)V"), &[JValue::from(&extras)])?;
        }
        env.call_method(&cm, jni_str!("setPrimaryClip"), jni_sig!("(Landroid/content/ClipData;)V"), &[JValue::from(&clip)])?;
        Ok(())
    });
    match r {
        Ok(()) => {
            log::info!("clipboard: set {} chars", text.chars().count());
            true
        }
        Err(e) => {
            log::warn!("clipboard: JNI failed: {e}");
            false
        }
    }
}

// ----------------------------------------------------------- test triggers

/// Crash on purpose (typed `about:crashes?segv` / `?abort`).
pub fn trigger_native(segv: bool) -> ! {
    crash::event(format_args!("test trigger: {}", if segv { "segv" } else { "abort" }));
    if segv {
        // SAFETY: deliberate invalid write.
        unsafe { std::ptr::write_volatile(8 as *mut u32, 1) };
    }
    std::process::abort()
}
