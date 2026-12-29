//! Crash capture: the platform-independent half.
//!
//! * A global lock-free ring of the last UI events (touch, scroll route,
//!   navigation, tab switches...) pre-formatted into fixed-size slots, and
//!   the current URL in a static buffer. Both can be read from a signal
//!   handler. Slots are claimed with an atomic counter and written without
//!   a lock, so a reader racing a writer (or two writers lapping each
//!   other) may see a torn entry; that is accepted for a diagnostic aid.
//! * Report formatting, the crash directory (listing, rotation, read
//!   markers, merging a panic or an exit record into a native report) and
//!   the async-signal-safe text helpers used by the Android signal handler
//!   (`crash_native`).
//!
//! Limits of the native side: frame-pointer walks need frames built with
//! frame pointers (JIT-generated code may have none, and the walk stops at
//! the first frame that fails its sanity checks); a stack overflow on a
//! thread without a signal stack cannot run the handler; SIGKILL (the
//! low-memory killer) cannot be caught, which is why the ring is also
//! persisted periodically and Android's own exit records are read on the
//! next start.

#[cfg(any(test, target_os = "android"))]
pub(crate) mod recovery;

use std::cell::UnsafeCell;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Slots in the event ring.
pub const RING_SLOTS: usize = 64;
/// Bytes per slot (longer entries are truncated).
pub const SLOT_BYTES: usize = 120;
/// Longest URL kept for the crash report.
pub const URL_BYTES: usize = 512;
/// Crash reports kept in the crash directory.
pub const KEEP_REPORTS: usize = 5;
/// Maximum age of an unread report eligible for the startup banner.
const BANNER_AGE_SECS: u64 = 24 * 60 * 60;

// ------------------------------------------------------------ static buffer

/// A byte buffer in a static: set from normal code, read from anywhere
/// (including a signal handler). A reader racing a writer may see a mix.
pub struct StaticBuf<const N: usize> {
    len: AtomicUsize,
    data: UnsafeCell<[u8; N]>,
}

// SAFETY: plain bytes; torn reads are accepted (see the module docs).
unsafe impl<const N: usize> Sync for StaticBuf<N> {}

impl<const N: usize> StaticBuf<N> {
    pub const fn new() -> Self {
        StaticBuf { len: AtomicUsize::new(0), data: UnsafeCell::new([0; N]) }
    }

    /// Replace the content (truncated to N bytes on a char boundary).
    pub fn set(&self, text: &str) {
        let n = floor_boundary(text, N);
        self.len.store(0, Ordering::Release);
        // SAFETY: at most N bytes are written inside the array.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), self.data.get().cast::<u8>(), n) };
        self.len.store(n, Ordering::Release);
    }

    /// The bytes, without allocation (valid UTF-8 unless torn).
    pub fn bytes(&self) -> &[u8] {
        let n = self.len.load(Ordering::Acquire).min(N);
        // SAFETY: n <= N.
        unsafe { std::slice::from_raw_parts(self.data.get().cast::<u8>(), n) }
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

impl<const N: usize> Default for StaticBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Largest index <= `max` that is a char boundary of `s`.
fn floor_boundary(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    let mut n = max;
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

// ------------------------------------------------------------- stack writer

/// A `fmt::Write` into a fixed array: no heap, truncates at a char boundary.
pub struct FixedBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FixedBuf<N> {
    pub const fn new() -> Self {
        FixedBuf { buf: [0; N], len: 0 }
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(N - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
    }
    /// Append an unsigned decimal (no formatting machinery, signal safe).
    pub fn push_dec(&mut self, n: u64) {
        let mut tmp = [0u8; 20];
        let k = fmt_dec(&mut tmp, n);
        self.push_bytes(&tmp[..k]);
    }
    /// Append `0x` and lowercase hex.
    pub fn push_hex(&mut self, n: u64) {
        let mut tmp = [0u8; 18];
        let k = fmt_hex(&mut tmp, n);
        self.push_bytes(&tmp[..k]);
    }
}

impl<const N: usize> Default for FixedBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for FixedBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = floor_boundary(s, N - self.len);
        self.push_bytes(&s.as_bytes()[..n]);
        Ok(())
    }
}

/// Decimal digits of `n` into `out` (at least 20 bytes); returns the length.
pub fn fmt_dec(out: &mut [u8], mut n: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut i = 20;
    loop {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let k = 20 - i;
    out[..k].copy_from_slice(&tmp[i..]);
    k
}

/// `0x` plus lowercase hex digits of `n` into `out` (at least 18 bytes).
pub fn fmt_hex(out: &mut [u8], n: u64) -> usize {
    out[0] = b'0';
    out[1] = b'x';
    let mut digits = 1;
    while digits < 16 && (n >> (4 * digits)) != 0 {
        digits += 1;
    }
    for i in 0..digits {
        let d = ((n >> (4 * (digits - 1 - i))) & 0xf) as u8;
        out[2 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
    }
    2 + digits
}

/// Name of a fatal signal number.
pub fn signal_name(sig: i32) -> &'static str {
    match sig {
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        11 => "SIGSEGV",
        _ => "SIG?",
    }
}

// ------------------------------------------------------------- frame walk

/// Walk an AArch64-style frame-pointer chain starting at `fp`: each frame
/// holds `[next fp, return address]`. A step must be 16-byte aligned,
/// strictly above the previous frame and inside `[sp, sp + 8 MiB)`.
/// Stores the return addresses in `out` and returns how many.
///
/// # Safety
/// `fp` and `sp` must come from the current thread's registers (or a
/// signal context for it); memory in the checked range is read.
pub unsafe fn walk_frames(mut fp: usize, sp: usize, out: &mut [usize]) -> usize {
    const SPAN: usize = 8 << 20;
    let mut n = 0;
    let mut prev = 0usize;
    while n < out.len() {
        if fp % 16 != 0 || fp < sp || fp.saturating_add(16) > sp.saturating_add(SPAN) || fp <= prev {
            break;
        }
        let next = unsafe { *(fp as *const usize) };
        let ret = unsafe { *((fp + 8) as *const usize) };
        if ret == 0 {
            break;
        }
        out[n] = ret;
        n += 1;
        prev = fp;
        fp = next;
    }
    n
}

// -------------------------------------------------------------- event ring

struct Slot {
    seq: AtomicUsize,
    len: AtomicUsize,
    data: UnsafeCell<[u8; SLOT_BYTES]>,
}

impl Slot {
    const EMPTY: Slot = Slot { seq: AtomicUsize::new(0), len: AtomicUsize::new(0), data: UnsafeCell::new([0; SLOT_BYTES]) };
}

/// The event ring (see the module docs for the tearing caveat).
pub struct Ring {
    next: AtomicUsize,
    slots: [Slot; RING_SLOTS],
}

// SAFETY: slots are plain bytes guarded by atomics for ordering only.
unsafe impl Sync for Ring {}

impl Ring {
    pub const fn new() -> Self {
        Ring { next: AtomicUsize::new(0), slots: [Slot::EMPTY; RING_SLOTS] }
    }

    /// Record one entry prefixed with `+<ms>ms `.
    pub fn push(&self, ms: u64, args: fmt::Arguments<'_>) {
        let mut line = FixedBuf::<SLOT_BYTES>::new();
        line.push_bytes(b"+");
        line.push_dec(ms);
        line.push_bytes(b"ms ");
        let _ = line.write_fmt(args);
        let idx = self.next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.slots[idx % RING_SLOTS];
        slot.len.store(0, Ordering::Release);
        // SAFETY: line.len() <= SLOT_BYTES.
        unsafe { std::ptr::copy_nonoverlapping(line.as_bytes().as_ptr(), slot.data.get().cast::<u8>(), line.len()) };
        slot.len.store(line.len(), Ordering::Release);
        slot.seq.store(idx + 1, Ordering::Release);
    }

    /// Entries recorded so far (a changing value means new events).
    pub fn count(&self) -> usize {
        self.next.load(Ordering::Acquire)
    }

    /// Oldest-first raw entries, without allocation (signal safe).
    pub fn for_each_raw(&self, mut f: impl FnMut(&[u8])) {
        let end = self.next.load(Ordering::Acquire);
        let start = end.saturating_sub(RING_SLOTS);
        for idx in start..end {
            let slot = &self.slots[idx % RING_SLOTS];
            if slot.seq.load(Ordering::Acquire) == 0 {
                continue;
            }
            let n = slot.len.load(Ordering::Acquire).min(SLOT_BYTES);
            // SAFETY: n <= SLOT_BYTES.
            let bytes = unsafe { std::slice::from_raw_parts(slot.data.get().cast::<u8>(), n) };
            f(bytes);
        }
    }

    /// Oldest-first entries as text.
    pub fn snapshot(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.for_each_raw(|b| out.push(String::from_utf8_lossy(b).into_owned()));
        out
    }
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}

// The Android activity, the native signal handler and the panic hook
// share one process. Suppress collection itself so even a later normal
// report cannot pick up a private URL or event from the ring.
#[cfg(target_os = "android")]
static PRIVATE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "android")]
pub(crate) fn set_private_window(private: bool) {
    PRIVATE.store(private, Ordering::SeqCst);
}

#[cfg(target_os = "android")]
pub(crate) fn private_window() -> bool {
    PRIVATE.load(Ordering::SeqCst)
}

static RING: Ring = Ring::new();
static CURRENT_URL: StaticBuf<URL_BYTES> = StaticBuf::new();
static START: OnceLock<Instant> = OnceLock::new();
static TAB_URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The global ring (read by the signal handler).
pub fn ring() -> &'static Ring {
    &RING
}

/// The active tab's URL buffer (read by the signal handler).
pub fn current_url_buf() -> &'static StaticBuf<URL_BYTES> {
    &CURRENT_URL
}

/// Milliseconds since the first call (the event clock).
pub fn uptime_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Record a UI event: `crash::event(format_args!("tap {x},{y}"))`.
pub fn event(args: fmt::Arguments<'_>) {
    #[cfg(target_os = "android")]
    if private_window() { return; }
    RING.push(uptime_ms(), args);
}

pub fn set_current_url(url: &str) {
    CURRENT_URL.set(url);
}

/// The URLs of all open tabs, for the panic path.
pub fn set_tab_urls(urls: Vec<String>) {
    if let Ok(mut g) = TAB_URLS.lock() {
        *g = urls;
    }
}

/// The tab URLs if the lock is free (never blocks).
pub fn tab_urls() -> Vec<String> {
    TAB_URLS.try_lock().map(|g| g.clone()).unwrap_or_default()
}

// --------------------------------------------------------- panic bookkeeping

static PANICS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Remember the report of a panic on `thread` (the last few are kept):
/// panics may be caught, so it is promoted to a crash file only when the
/// panic turns out to be fatal.
pub fn store_panic_report(thread: &str, report: &str) {
    if let Ok(mut g) = PANICS.try_lock() {
        g.retain(|(t, _)| t != thread);
        g.push((thread.to_string(), report.to_string()));
        if g.len() > 8 {
            g.remove(0);
        }
    }
}

/// The most recent stored panic report of a thread whose name is not
/// `except` (a tab crash arrives on the UI thread; its panic happened on
/// the content thread).
pub fn latest_panic_report_not_on(except: &str) -> Option<String> {
    PANICS.lock().ok().and_then(|g| g.iter().rev().find(|(t, _)| t != except).map(|(_, r)| r.clone()))
}

/// The stored report of the named thread.
pub fn panic_report_of(thread: &str) -> Option<String> {
    PANICS.lock().ok().and_then(|g| g.iter().rev().find(|(t, _)| t == thread).map(|(_, r)| r.clone()))
}

// ----------------------------------------------------------------- time

/// Unix seconds now.
pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// (year, month, day, hour, minute, second) in UTC.
pub fn civil(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let days = secs / 86400;
    let rem = secs % 86400;
    // Howard Hinnant's civil-from-days.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as u64, m as u64, d as u64, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `2026-12-07 14:03:09 UTC`.
pub fn utc_text(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

/// `20261207-140309` (file names).
pub fn utc_stamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

// ------------------------------------------------------------------ report

/// What a report says.
#[derive(Default)]
pub struct Report<'a> {
    /// `panic`, `signal`, `exit`, `tab` or `session`.
    pub kind: &'a str,
    pub unix_secs: u64,
    pub version: &'a str,
    pub revision: &'a str,
    pub device: &'a str,
    pub thread: &'a str,
    pub message: &'a str,
    pub location: &'a str,
    pub backtrace: &'a str,
    /// Raw return addresses, already formatted (`pc 0x... lib+0x...`).
    pub frames: &'a [String],
    pub memory: &'a str,
    pub urls: &'a [String],
    pub events: &'a [String],
}

/// Format a report as text.
pub fn format_report(r: &Report) -> String {
    let mut s = String::new();
    s.push_str("RabbitHole crash report\n");
    let _ = writeln!(s, "kind: {}", r.kind);
    let _ = writeln!(s, "time: {}", utc_text(r.unix_secs));
    let _ = writeln!(s, "version: {} ({})", r.version, if r.revision.is_empty() { "unknown revision" } else { r.revision });
    if !r.device.is_empty() {
        let _ = writeln!(s, "device: {}", r.device.trim_end());
    }
    if !r.thread.is_empty() {
        let _ = writeln!(s, "thread: {}", r.thread);
    }
    if !r.message.is_empty() {
        let _ = writeln!(s, "message: {}", r.message);
    }
    if !r.location.is_empty() {
        let _ = writeln!(s, "location: {}", r.location);
    }
    if !r.memory.is_empty() {
        let _ = writeln!(s, "memory: {}", r.memory.trim());
    }
    if !r.backtrace.is_empty() {
        let _ = writeln!(s, "\n--- backtrace ---\n{}", r.backtrace.trim_end());
    }
    if !r.frames.is_empty() {
        s.push_str("\n--- frames ---\n");
        for f in r.frames {
            let _ = writeln!(s, "{f}");
        }
    }
    s.push_str("\n--- tabs ---\n");
    for u in r.urls {
        let _ = writeln!(s, "{u}");
    }
    s.push_str("\n--- events (oldest first) ---\n");
    for e in r.events {
        let _ = writeln!(s, "{e}");
    }
    s
}

/// The text of the persisted event file: ring, current URL and memory.
pub fn format_state(memory: &str) -> String {
    let mut s = String::from("RabbitHole last known state\n");
    let _ = writeln!(s, "time: {}", utc_text(unix_now()));
    let _ = writeln!(s, "origin: {}", url_origin(&CURRENT_URL.to_string_lossy()));
    if !memory.is_empty() {
        let _ = writeln!(s, "memory: {}", memory.trim());
    }
    s.push_str("--- events (oldest first) ---\n");
    for e in RING.snapshot() {
        let _ = writeln!(s, "{e}");
    }
    s
}

/// `VmRSS` and `VmHWM` of this process as one line.
pub fn memory_line() -> String {
    let Ok(text) = std::fs::read_to_string("/proc/self/status") else { return String::new() };
    let pick = |key: &str| text.lines().find(|l| l.starts_with(key)).map(|l| l[key.len()..].trim().replace(char::is_whitespace, "")).unwrap_or_default();
    let (rss, hwm) = (pick("VmRSS:"), pick("VmHWM:"));
    if rss.is_empty() && hwm.is_empty() {
        String::new()
    } else {
        format!("VmRSS {rss}, VmHWM {hwm}")
    }
}

// --------------------------------------------------------- crash directory

/// Is `name` one of our crash report file names? (Strict: it is used to
/// pick files from the page-visible `rabbithole://crash/copy` action.)
pub fn is_crash_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("crash-").and_then(|r| r.strip_suffix(".txt")) else { return false };
    let digits = |s: &str, n: Option<usize>| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && n.map_or(true, |n| s.len() == n);
    if let Some(secs) = rest.strip_suffix("-native") {
        return digits(secs, None) && secs.len() <= 12;
    }
    let mut parts = rest.split('-');
    let (Some(date), Some(time), Some(kind), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
    digits(date, Some(8)) && digits(time, Some(6)) && matches!(kind, "panic" | "tab" | "exit" | "unexpected" | "note")
}

/// The kind encoded in a crash file name.
pub fn name_kind(name: &str) -> &'static str {
    let stem = name.strip_suffix(".txt").unwrap_or(name);
    if stem.ends_with("-native") {
        "native"
    } else if stem.ends_with("-panic") {
        "panic"
    } else if stem.ends_with("-tab") {
        "tab"
    } else if stem.ends_with("-exit") {
        "exit"
    } else if stem.ends_with("-unexpected") {
        "unexpected"
    } else if stem.ends_with("-note") {
        "note"
    } else {
        "?"
    }
}

/// A saved report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashFile {
    pub name: String,
    pub kind: &'static str,
    pub modified: SystemTime,
    pub unread: bool,
}

/// The crash directory (`crashes/` in the app's private data).
#[derive(Debug, Clone)]
pub struct CrashDir {
    dir: PathBuf,
}

const READ_LIST: &str = "read-list.txt";
const PANIC_LAST: &str = "panic-last.txt";
const MARKER: &str = "session-running";
const EXIT_SEEN: &str = "exit-seen";
const PACKAGE_STAMP: &str = "package-stamp";

impl CrashDir {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let _ = std::fs::create_dir_all(&dir);
        CrashDir { dir }
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    fn read_names(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(READ_LIST)).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default()
    }

    /// Reports, newest first.
    pub fn list(&self) -> Vec<CrashFile> {
        let read = self.read_names();
        let mut out: Vec<CrashFile> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                if !is_crash_name(&name) {
                    return None;
                }
                let modified = e.metadata().ok()?.modified().ok()?;
                let unread = !read.contains(&name);
                Some(CrashFile { kind: name_kind(&name), name, modified, unread })
            })
            .collect();
        out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
        out
    }

    pub fn unread(&self) -> Vec<CrashFile> {
        self.list().into_iter().filter(|f| f.unread).collect()
    }

    /// Name of the newest unread report less than 24 hours old at startup.
    pub fn banner_report(&self, now: u64) -> Option<String> {
        let oldest_secs = now.saturating_sub(BANNER_AGE_SECS - 1);
        let oldest = utc_stamp(oldest_secs);
        let newest = utc_stamp(now);
        self.unread()
            .into_iter()
            .filter(|f| f.kind != "note")
            .filter_map(|f| {
                // Imports and appends can update mtime, so compare the dates in the names.
                let (stamp, _) = f.name.strip_prefix("crash-")?.rsplit_once('-')?;
                let stamp = if f.kind == "native" {
                    let secs = stamp.parse().ok()?;
                    if !(oldest_secs..=now).contains(&secs) {
                        return None;
                    }
                    utc_stamp(secs)
                } else {
                    // A 24-hour window covers at most the two dates of its bounds.
                    if !(oldest.as_str()..=newest.as_str()).contains(&stamp)
                        || (&stamp[..8] != &oldest[..8] && &stamp[..8] != &newest[..8])
                        || &stamp[9..11] > "23"
                        || &stamp[11..13] > "59"
                        || &stamp[13..15] > "59"
                    {
                        return None;
                    }
                    stamp.to_string()
                };
                Some((stamp, f.name))
            })
            .max()
            .map(|(_, name)| name)
    }

    /// The text of a report (None for an invalid or missing name).
    pub fn read(&self, name: &str) -> Option<String> {
        if !is_crash_name(name) {
            return None;
        }
        std::fs::read(self.dir.join(name)).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    pub fn mark_read(&self, name: &str) {
        if !is_crash_name(name) {
            return;
        }
        let mut names = self.read_names();
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
            self.write_read_names(&names);
        }
    }

    pub fn mark_all_read(&self) {
        let mut names = self.read_names();
        for f in self.list() {
            if !names.contains(&f.name) {
                names.push(f.name);
            }
        }
        self.write_read_names(&names);
    }

    fn write_read_names(&self, names: &[String]) {
        let _ = std::fs::write(self.dir.join(READ_LIST), names.join("\n"));
    }

    /// Save a report and drop the oldest beyond `KEEP_REPORTS`. A `read`
    /// report is listed but raises no banner.
    pub fn write_report(&self, name: &str, text: &str, read: bool) -> bool {
        if !is_crash_name(name) || std::fs::write(self.dir.join(name), text).is_err() {
            return false;
        }
        if read {
            self.mark_read(name);
        }
        self.rotate(KEEP_REPORTS);
        true
    }

    /// Append to an existing report (it becomes the newest again).
    pub fn append(&self, name: &str, text: &str) -> bool {
        use std::io::Write as _;
        if !is_crash_name(name) {
            return false;
        }
        std::fs::OpenOptions::new().append(true).open(self.dir.join(name)).and_then(|mut f| f.write_all(text.as_bytes())).is_ok()
    }

    /// Keep the `keep` newest quiet notes and, separately, the `keep`
    /// newest other reports (frequent background-kill notes must never
    /// push real crashes out).
    pub fn rotate(&self, keep: usize) {
        let all = self.list();
        let (mut notes, mut others) = (0, 0);
        let mut kept = Vec::new();
        for f in &all {
            let n = if f.kind == "note" { &mut notes } else { &mut others };
            if *n < keep {
                *n += 1;
                kept.push(f.name.clone());
            } else {
                let _ = std::fs::remove_file(self.dir.join(&f.name));
            }
        }
        let names: Vec<String> = self.read_names().into_iter().filter(|n| kept.contains(n)).collect();
        self.write_read_names(&names);
    }

    pub fn delete_all(&self) {
        for f in self.list() {
            let _ = std::fs::remove_file(self.dir.join(&f.name));
        }
        let _ = std::fs::remove_file(self.dir.join(READ_LIST));
        let _ = std::fs::remove_file(self.dir.join(PANIC_LAST));
    }

    /// Where the last panic's report is kept (overwritten by each panic).
    pub fn panic_last_path(&self) -> PathBuf {
        self.dir.join(PANIC_LAST)
    }

    /// Where the periodically persisted event file goes.
    pub fn events_path(&self) -> PathBuf {
        self.dir.join("events-last.txt")
    }

    fn marker_path(&self) -> PathBuf {
        self.dir.join(MARKER)
    }

    /// Record that a session is in use (`pid`, start time).
    pub fn write_marker(&self, pid: i32, start: u64) {
        let _ = std::fs::write(self.marker_path(), format!("pid {pid}\nstart {start}\nbuild {}\n", version_label()));
    }

    /// The build that wrote the session marker (None for an older marker
    /// without it, or no marker).
    pub fn marker_build(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.marker_path()).ok()?;
        text.lines().find_map(|l| l.strip_prefix("build ").map(|b| b.trim().to_string()))
    }

    /// Read and remove the previous session's marker (garbage gives None
    /// but is removed too).
    pub fn take_marker(&self) -> Option<Marker> {
        let text = std::fs::read_to_string(self.marker_path()).ok();
        let _ = std::fs::remove_file(self.marker_path());
        let text = text?;
        let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.trim().parse::<u64>().ok());
        Some(Marker { pid: i32::try_from(field("pid ")?).ok()?, start: field("start ")? })
    }

    pub fn clear_marker(&self) {
        let _ = std::fs::remove_file(self.marker_path());
    }

    /// The `versionCode:lastUpdateTime` of the package at the previous start.
    pub fn package_stamp(&self) -> Option<String> {
        Some(std::fs::read_to_string(self.dir.join(PACKAGE_STAMP)).ok()?.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn set_package_stamp(&self, stamp: &str) {
        let _ = std::fs::write(self.dir.join(PACKAGE_STAMP), stamp);
    }

    /// Timestamp (ms) of the newest exit record already looked at.
    pub fn exit_seen(&self) -> Option<i64> {
        std::fs::read_to_string(self.dir.join(EXIT_SEEN)).ok()?.trim().parse().ok()
    }

    pub fn set_exit_seen(&self, ts_ms: i64) {
        let _ = std::fs::write(self.dir.join(EXIT_SEEN), ts_ms.to_string());
    }

    /// Is there a native or panic report written at or after `start`
    /// (unix secs)? It already accounts for that session's crash.
    pub fn has_crash_report_since(&self, start: u64) -> bool {
        let from = UNIX_EPOCH + Duration::from_secs(start);
        self.list().iter().any(|f| matches!(f.kind, "native" | "panic") && f.modified >= from)
    }

    /// A native report written right after a panic (the abort that follows
    /// a panic in a no-unwind frame): append `panic-last.txt` to the
    /// newest native report modified within 10 s after it. The panic file
    /// is removed either way. Returns the report name.
    pub fn attach_panic_to_native(&self) -> Option<String> {
        let path = self.panic_last_path();
        let panic_time = std::fs::metadata(&path).ok()?.modified().ok()?;
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);
        let target = self.list().into_iter().find(|f| f.kind == "native" && f.modified >= panic_time && f.modified.duration_since(panic_time).is_ok_and(|d| d <= Duration::from_secs(10)))?;
        self.append(&target.name, &format!("\n--- panic before the signal ---\n{text}"));
        Some(target.name)
    }

    /// Record an Android process-exit record: appended to a report of the
    /// same session (modified within 30 s of `exit_secs`), else saved as
    /// its own unread `exit` report. Returns the report name.
    pub fn merge_exit(&self, exit_secs: u64, text: &str) -> Option<String> {
        let at = UNIX_EPOCH + Duration::from_secs(exit_secs);
        let near = |t: SystemTime| {
            let d = match t.duration_since(at) {
                Ok(d) => d,
                Err(e) => e.duration(),
            };
            d <= Duration::from_secs(30)
        };
        if let Some(f) = self.list().into_iter().find(|f| !matches!(f.kind, "exit" | "tab" | "note" | "unexpected") && near(f.modified)) {
            self.append(&f.name, &format!("\n--- process exit record ---\n{text}"));
            return Some(f.name);
        }
        let name = format!("crash-{}-exit.txt", utc_stamp(exit_secs));
        self.write_report(&name, text, false).then_some(name)
    }
}

static GLOBAL_DIR: OnceLock<CrashDir> = OnceLock::new();

/// Set the crash directory of this process (Android start-up).
pub fn set_global_dir(dir: impl Into<PathBuf>) {
    let _ = GLOBAL_DIR.set(CrashDir::new(dir));
}

pub fn global_dir() -> Option<&'static CrashDir> {
    #[cfg(target_os = "android")]
    if private_window() { return None; }
    GLOBAL_DIR.get()
}

/// The report of a fresh `session` snapshot (for non-crash problems).
pub fn session_report(version: &str, revision: &str, device: &str) -> String {
    let events = RING.snapshot();
    let mut urls = tab_urls();
    if urls.is_empty() {
        urls.push(CURRENT_URL.to_string_lossy());
    }
    format_report(&Report { kind: "session", unix_secs: unix_now(), version, revision, device, memory: &memory_line(), urls: &urls, events: &events, ..Default::default() })
}

// ------------------------------------------------- start-up exit analysis

/// Android's name for an `ApplicationExitInfo` reason code.
pub fn reason_name(reason: i32) -> &'static str {
    match reason {
        1 => "EXIT_SELF",
        2 => "SIGNALED",
        3 => "LOW_MEMORY",
        4 => "CRASH",
        5 => "CRASH_NATIVE",
        6 => "ANR",
        7 => "INITIALIZATION_FAILURE",
        8 => "PERMISSION_CHANGE",
        9 => "EXCESSIVE_RESOURCE_USAGE",
        10 => "USER_REQUESTED",
        11 => "USER_STOPPED",
        12 => "DEPENDENCY_DIED",
        13 => "OTHER",
        14 => "FREEZER",
        15 => "PACKAGE_STATE_CHANGE",
        16 => "PACKAGE_UPDATED",
        _ => "UNKNOWN",
    }
}

/// Worth a report: everything except PERMISSION_CHANGE, USER_REQUESTED,
/// USER_STOPPED and PACKAGE_UPDATED. Unknown codes count (OEM killers
/// report odd ones).
pub fn exit_reason_interesting(reason: i32) -> bool {
    !matches!(reason, 8 | 10 | 11 | 16)
}

/// The app itself failed: CRASH, CRASH_NATIVE, ANR, INITIALIZATION_FAILURE.
fn exit_reason_severe(reason: i32) -> bool {
    matches!(reason, 4..=7)
}

/// The system's reason for a process end, in words.
fn exit_reason_words(reason: i32) -> Option<&'static str> {
    Some(match reason {
        2 => "stopped by a signal",
        3 => "low memory",
        9 => "excessive resource use",
        10 => "closed by the user or the system",
        11 => "stopped by the user",
        12 => "a system component stopped",
        13 => "closed by the system",
        14 => "frozen by the system",
        _ => return None,
    })
}

/// The exit reason codes a report states about its own run: its head and a
/// record added later, not the unfiltered list of all records.
fn report_reasons(text: &str) -> impl Iterator<Item = i32> + '_ {
    let head = text.split("\n--- process exit records").next().unwrap_or(text);
    let late = text.split_once("(recorded after this report) ---").map_or("", |(_, s)| s);
    head.lines().chain(late.lines()).filter_map(|l| l.strip_prefix("reason: ")?.strip_suffix(')')?.rsplit_once('(')?.1.parse().ok())
}

/// What the bar and `about:crashes` call a report, longest wording first.
/// "Crashed" is kept for failures of the app itself.
pub fn report_words(kind: &str, text: &str) -> Vec<String> {
    if matches!(kind, "panic" | "native") || report_reasons(text).any(exit_reason_severe) {
        return vec!["RabbitHole crashed".into()];
    }
    // The last one fits beside the two buttons on a phone.
    let mut words = vec!["RabbitHole closed unexpectedly".to_string(), "Closed unexpectedly".to_string(), "Unexpected exit".to_string()];
    if let Some(reason) = report_reasons(text).find_map(exit_reason_words) {
        words.insert(0, format!("RabbitHole closed unexpectedly ({reason})"));
    }
    words
}

/// The session marker: a session was in use (foreground) when written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker {
    pub pid: i32,
    /// Unix seconds.
    pub start: u64,
}

static SESSION: OnceLock<(i32, u64)> = OnceLock::new();

/// Mark the session as in use (`true`, keeping the process's original
/// start time across resumes) or not (`false`: backgrounded or closed
/// cleanly). A no-op without a crash directory (desktop).
pub fn mark_running(on: bool) {
    let Some(dir) = global_dir() else { return };
    let hidden = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
    running_marker(dir, on, *hidden, || *SESSION.get_or_init(|| (std::process::id() as i32, unix_now())));
}

/// `hidden`: the activity stopped while the event loop was still catching
/// up, so a late "in use" must not bring the marker back.
fn running_marker(dir: &CrashDir, on: bool, hidden: bool, session: impl FnOnce() -> (i32, u64)) {
    if !on {
        dir.clear_marker();
    } else if !hidden {
        let (pid, start) = session();
        dir.write_marker(pid, start);
    }
}

/// Held while the marker is written or removed: two threads do both.
static HIDDEN: Mutex<bool> = Mutex::new(false);

/// The activity was stopped or started, told on its own thread: the marker
/// must be gone before `onStop` returns, because the process may be ended
/// (`System.exit`, swipe from recents) before the event loop gets the news.
pub fn set_hidden(hidden: bool) {
    let mut now = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
    *now = hidden;
    if let Some(dir) = global_dir() {
        visibility_marker(dir, hidden, SESSION.get().copied());
    }
}

/// Before the start-up scan there is no session, and the marker on disk is
/// still the previous run's: a start must not overwrite it.
fn visibility_marker(dir: &CrashDir, hidden: bool, session: Option<(i32, u64)>) {
    if hidden {
        dir.clear_marker();
    } else if let Some((pid, start)) = session {
        dir.write_marker(pid, start);
    }
}

static UPDATED: AtomicBool = AtomicBool::new(false);

/// The package was installed or updated since the previous start (decided
/// by the start-up scan): the previous run ended by that, not by a crash.
pub fn updated_since_last_run() -> bool {
    UPDATED.load(Ordering::Relaxed)
}

pub fn set_updated_since_last_run(on: bool) {
    UPDATED.store(on, Ordering::Relaxed);
}

/// Was the package installed or updated since the stored stamp? No stored
/// stamp (first start with this feature) or an unreadable current one
/// never counts.
pub fn package_changed(stored: Option<&str>, current: Option<&str>) -> bool {
    matches!((stored, current), (Some(a), Some(b)) if a != b)
}

/// One `ApplicationExitInfo` of the previous runs.
#[derive(Debug, Clone, Default)]
pub struct ExitRecord {
    pub ts_ms: i64,
    pub pid: i32,
    pub reason: i32,
    pub status: i32,
    pub importance: i32,
    pub pss_kb: i64,
    pub rss_kb: i64,
    pub description: String,
    /// ANR trace (reason 6 only).
    pub trace: Option<String>,
}

/// What to do with an exit record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Unread report eligible for the "closed unexpectedly" bar.
    Banner,
    /// Quiet note, listed in `about:crashes` only.
    Note,
    Ignore,
}

/// IMPORTANCE_VISIBLE: at most this is "the user could see the app".
const IMPORTANCE_VISIBLE: i32 = 200;
/// Most exit records examined per start.
pub const MAX_EXIT_RECORDS: usize = 16;

/// A non-severe record whose importance says the app was not visible
/// (perceptible, service, top-sleeping, cached, ...): the system closed it
/// in the background. Importance 0 means unknown and does not count. Vendor
/// killers (description like "[UNKNOWN] o-kill(4010)") fall under this rule.
fn closed_in_background(r: &ExitRecord) -> bool {
    !exit_reason_severe(r.reason) && r.importance > IMPORTANCE_VISIBLE
}

/// Decide what each exit record (newer than the stored `exit-seen`,
/// newest first) deserves, plus the marker-only case. `first_scan`: no
/// `exit-seen` yet, so only the newest record counts. `covered(start)`:
/// a native/panic report exists at or after that time. The index is into
/// `records`, `usize::MAX` for the marker-only banner. `updated`: the
/// package was installed or updated since the previous run, so the system
/// ending that run is not a crash (a severe reason still counts).
/// With a marker, a record that ended before the marker's run started
/// belongs to an older launch and is ignored.
pub fn plan_startup(marker: Option<&Marker>, records: &[ExitRecord], first_scan: bool, updated: bool, covered: impl Fn(u64) -> bool) -> Vec<(usize, Verdict)> {
    let n = if first_scan { records.len().min(1) } else { records.len().min(MAX_EXIT_RECORDS) };
    let mut plan = Vec::new();
    for (i, r) in records.iter().enumerate().take(n) {
        let same = marker.is_some_and(|m| m.pid == r.pid);
        let older_launch = marker.is_some_and(|m| r.pid != m.pid && r.ts_ms < (m.start as i64).saturating_mul(1000));
        let verdict = if r.reason == 1 && r.status == 0 {
            // EXIT_SELF, status 0: the app ended itself on purpose (relaunch).
            Verdict::Ignore
        } else if older_launch || (updated && !exit_reason_severe(r.reason)) {
            Verdict::Ignore
        } else if !exit_reason_interesting(r.reason) {
            if same {
                Verdict::Note
            } else {
                Verdict::Ignore
            }
        } else if exit_reason_severe(r.reason) {
            Verdict::Banner
        } else if closed_in_background(r) {
            // The system's importance beats a stale in-use marker.
            Verdict::Note
        } else if same || r.importance <= IMPORTANCE_VISIBLE {
            Verdict::Banner
        } else {
            Verdict::Note
        };
        plan.push((i, verdict));
    }
    if let Some(m) = marker {
        if !updated && !records.iter().any(|r| r.pid == m.pid) && !covered(m.start) {
            plan.push((usize::MAX, Verdict::Banner));
        }
    }
    plan
}

/// `time, pid, reason, ...` blocks for every record (the unfiltered list
/// that goes into each start-up report).
pub fn format_exit_records(records: &[ExitRecord]) -> String {
    let mut s = String::from("--- process exit records since the last start (unfiltered) ---\n");
    if records.is_empty() {
        s.push_str("(none)\n");
    }
    for r in records {
        s.push_str(&format_exit_record(r));
        s.push('\n');
    }
    s
}

/// One record as a text block (also logged at start-up).
pub fn format_exit_record(r: &ExitRecord) -> String {
    format!(
        "time: {}\npid: {}\nreason: {} ({})\nstatus: {}\nimportance: {}\npss: {} kB\nrss: {} kB\ndescription: {}\n",
        utc_text((r.ts_ms.max(0) / 1000) as u64),
        r.pid,
        reason_name(r.reason),
        r.reason,
        r.status,
        r.importance,
        r.pss_kb,
        r.rss_kb,
        r.description
    )
}

/// "summary: closed unexpectedly (low memory)" or "summary: crashed".
fn summary_line(reason: Option<i32>) -> String {
    match reason {
        Some(r) if exit_reason_severe(r) => "summary: crashed\n".into(),
        Some(r) => match exit_reason_words(r) {
            Some(words) => format!("summary: closed unexpectedly ({words})\n"),
            None => "summary: closed unexpectedly\n".into(),
        },
        None => "summary: closed unexpectedly\n".into(),
    }
}

fn report_head(kind: &str, secs: u64) -> String {
    let rev = revision();
    let mut s = format!("RabbitHole crash report\nkind: {kind}\ntime: {}\nversion: {VERSION} ({})\n", utc_text(secs), if rev.is_empty() { "unknown revision" } else { rev });
    if !device().is_empty() {
        let _ = writeln!(s, "device: {}", device().trim_end());
    }
    s
}

fn report_tail(s: &mut String, all_records: &str, state: &str) {
    s.push('\n');
    s.push_str(all_records);
    if !state.is_empty() {
        s.push_str("\n--- persisted state of the previous run ---\n");
        s.push_str(&redact_urls(state));
    }
}

/// An `exit` (or quiet `note`) report for one exit record.
pub fn format_exit_report(kind: &str, r: &ExitRecord, marker: Option<&Marker>, all_records: &str, state: &str) -> String {
    let mut s = report_head(kind, (r.ts_ms.max(0) / 1000) as u64);
    s.push_str(&summary_line(Some(r.reason)));
    let _ = writeln!(s, "reason: {} ({})\nstatus: {}\nimportance: {}", reason_name(r.reason), r.reason, r.status, r.importance);
    let fg = if closed_in_background(r) {
        if marker.is_some_and(|m| m.pid == r.pid) {
            format!("no (importance {}; stale in-use marker)", r.importance)
        } else {
            format!("no (importance {})", r.importance)
        }
    } else if marker.is_some_and(|m| m.pid == r.pid) {
        "yes (marker present)".to_string()
    } else if r.importance <= IMPORTANCE_VISIBLE {
        format!("yes (importance {})", r.importance)
    } else {
        format!("no (importance {})", r.importance)
    };
    let _ = writeln!(s, "foreground at exit: {fg}\npss: {} kB\nrss: {} kB\ndescription: {}", r.pss_kb, r.rss_kb, r.description);
    if closed_in_background(r) {
        s.push_str("classified: closed by the system in the background (not a crash)\n");
    }
    if let Some(t) = &r.trace {
        s.push_str("\n--- ANR trace (first 64 KiB) ---\n");
        s.push_str(t);
        s.push('\n');
    }
    report_tail(&mut s, all_records, state);
    s
}

/// Android records a process exit asynchronously (an ANR or a kill can land
/// seconds after the user has started the app again), so an `unexpected`
/// report is completed later: the block for the record of the process `pid`
/// once it shows up, with its ANR trace if it has one.
pub fn late_exit_text(records: &[ExitRecord], pid: i32) -> Option<String> {
    let r = records.iter().find(|r| r.pid == pid)?;
    let mut s = String::from("\n--- exit record of that process (recorded after this report) ---\n");
    s.push_str(&format_exit_record(r));
    if let Some(t) = &r.trace {
        s.push_str("\n--- ANR trace (first 64 KiB) ---\n");
        s.push_str(t);
        s.push('\n');
    }
    Some(s)
}

/// The last `max_lines` lines of the previous process's own log (what the
/// app may read of logcat: its own uid), as a report section.
pub fn previous_log_text(log: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("--------- beginning of")).collect();
    let mut s = String::from("\n--- log of that process (last lines) ---\n");
    if lines.is_empty() {
        s.push_str("(none)\n");
    }
    for l in &lines[lines.len().saturating_sub(max_lines)..] {
        s.push_str(&redact_urls(l));
        s.push('\n');
    }
    s
}

/// The report for a session that died while in use with no exit record.
pub fn format_unexpected_report(m: &Marker, now: u64, all_records: &str, state: &str) -> String {
    let mut s = report_head("unexpected", now);
    s.push_str(&summary_line(None));
    let _ = writeln!(s, "reason: none recorded (Android < 11 or record missing)\nforeground at exit: yes (marker present)\nsession start: {} (pid {})", utc_text(m.start), m.pid);
    report_tail(&mut s, all_records, state);
    s
}

/// Look at the previous run once at start-up: plan, write the reports,
/// remember the newest record. Returns the names written or extended.
/// `records` newest first (any order is sorted); `state` is the persisted
/// `events-last.txt`.
pub fn run_startup(dir: &CrashDir, marker: Option<Marker>, records: &[ExitRecord], state: &str, updated: bool) -> Vec<String> {
    let seen = dir.exit_seen();
    let mut fresh: Vec<ExitRecord> = records.iter().filter(|r| seen.map_or(true, |s| r.ts_ms > s)).cloned().collect();
    fresh.sort_by(|a, b| b.ts_ms.cmp(&a.ts_ms));
    fresh.truncate(MAX_EXIT_RECORDS);
    let all = format_exit_records(&fresh);
    let plan = plan_startup(marker.as_ref(), &fresh, seen.is_none(), updated, |start| dir.has_crash_report_since(start));
    let mut written = Vec::new();
    for (i, verdict) in plan {
        let name = match (verdict, fresh.get(i)) {
            (Verdict::Ignore, _) => None,
            (Verdict::Banner, Some(r)) => dir.merge_exit(r.ts_ms.max(0) as u64 / 1000, &format_exit_report("exit", r, marker.as_ref(), &all, state)),
            (Verdict::Note, Some(r)) => {
                let name = format!("crash-{}-note.txt", utc_stamp(r.ts_ms.max(0) as u64 / 1000));
                dir.write_report(&name, &format_exit_report("note", r, marker.as_ref(), &all, state), true).then_some(name)
            }
            (Verdict::Banner, None) => marker.as_ref().and_then(|m| {
                let now = unix_now();
                let name = format!("crash-{}-unexpected.txt", utc_stamp(now));
                dir.write_report(&name, &format_unexpected_report(m, now, &all, state), false).then_some(name)
            }),
            (Verdict::Note, None) => None,
        };
        written.extend(name);
    }
    if let Some(newest) = fresh.first() {
        dir.set_exit_seen(newest.ts_ms);
    }
    written
}

// ------------------------------------------------------------ privacy

/// `scheme://host[:port]` of a URL; `about:` / `data:` / `blob:` give the
/// scheme only. Never includes a path, query, fragment or credentials.
pub fn url_origin(url: &str) -> String {
    let url = url.trim();
    for scheme in ["about:", "data:", "blob:", "javascript:"] {
        if url.len() >= scheme.len() && url[..scheme.len()].eq_ignore_ascii_case(scheme) {
            return scheme.to_ascii_lowercase();
        }
    }
    let Some(i) = url.find("://") else { return String::new() };
    let rest = &url[i + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    format!("{}://{}", &url[..i], auth)
}

/// Cut every URL-looking token to its origin (`data:` / `blob:` tokens
/// become `data:…` / `blob:…`); other text and whitespace are kept.
pub fn redact_urls(text: &str) -> String {
    fn flush(tok: &mut String, out: &mut String) {
        if tok.starts_with("data:") {
            out.push_str("data:…");
        } else if tok.starts_with("blob:") {
            out.push_str("blob:…");
        } else if let Some(i) = tok.find("://") {
            let start = tok[..i].rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))).map_or(0, |p| p + 1);
            out.push_str(&tok[..start]);
            out.push_str(&url_origin(&tok[start..]));
        } else {
            out.push_str(tok);
        }
        tok.clear();
    }
    let (mut out, mut tok) = (String::with_capacity(text.len()), String::new());
    for c in text.chars() {
        if c.is_whitespace() {
            flush(&mut tok, &mut out);
            out.push(c);
        } else {
            tok.push(c);
        }
    }
    flush(&mut tok, &mut out);
    out
}

/// `VmHWM` in kB from a `memory_line()` text.
pub fn hwm_kb(memory: &str) -> Option<u64> {
    memory.split("VmHWM ").nth(1)?.trim().trim_end_matches("kB").parse().ok()
}

// ------------------------------------------------------------ build info

/// The workspace version (from Cargo).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The git revision the build was made from (`RABBITHOLE_GIT_REV`), or "".
pub fn revision() -> &'static str {
    option_env!("RABBITHOLE_GIT_REV").unwrap_or("")
}

/// The version with the revision when the build names one, e.g.
/// "0.2.65 (4635a20d)".
pub fn version_label() -> String {
    match revision() {
        "" => VERSION.to_string(),
        rev => format!("{VERSION} ({rev})"),
    }
}

static DEVICE: OnceLock<String> = OnceLock::new();

/// The device description (Android release, model...), set at start-up.
pub fn set_device(text: &str) {
    let _ = DEVICE.set(text.to_string());
}

pub fn device() -> &'static str {
    DEVICE.get().map(String::as_str).unwrap_or("")
}

/// A tab's content thread panicked: keep its report (read, so no banner)
/// where `about:crashes` lists it. A no-op without a crash directory.
pub fn save_tab_crash(reason: &str) {
    let Some(dir) = global_dir() else { return };
    let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
    let text = latest_panic_report_not_on(&thread).unwrap_or_else(|| {
        let events = RING.snapshot();
        format_report(&Report { kind: "tab", unix_secs: unix_now(), version: VERSION, revision: revision(), device: device(), message: reason, urls: &tab_urls(), events: &events, ..Default::default() })
    });
    dir.write_report(&format!("crash-{}-tab.txt", utc_stamp(unix_now())), &text, true);
}

// ------------------------------------------------------- test triggers

/// What a typed `about:crashes?...` address triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Panic,
    Segv,
    Abort,
    TabPanic,
    /// SIGKILL on itself: like an OEM killer, no handler runs.
    Kill,
    /// `exit(3)`: Android records EXIT_SELF with status 3.
    Exit,
}

/// Recognise a test trigger typed in the address bar (exact text only).
pub fn trigger_for(typed: &str) -> Option<Trigger> {
    match typed {
        "about:crashes?panic" => Some(Trigger::Panic),
        "about:crashes?segv" => Some(Trigger::Segv),
        "about:crashes?abort" => Some(Trigger::Abort),
        "about:crashes?tabpanic" => Some(Trigger::TabPanic),
        "about:crashes?kill" => Some(Trigger::Kill),
        "about:crashes?exit" => Some(Trigger::Exit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rh-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn set_mtime(dir: &CrashDir, name: &str, secs: u64) {
        let f = std::fs::File::options().write(true).open(dir.path().join(name)).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    #[test]
    fn a_stopped_activity_leaves_no_marker_and_a_start_keeps_the_old_one() {
        let dir = CrashDir::new(temp("visibility"));
        std::fs::create_dir_all(dir.path()).unwrap();
        dir.write_marker(7, 100);
        // onStart before the start-up scan: the previous run's marker stays.
        visibility_marker(&dir, false, None);
        assert_eq!(dir.take_marker(), Some(Marker { pid: 7, start: 100 }));
        visibility_marker(&dir, false, Some((9, 200)));
        visibility_marker(&dir, true, Some((9, 200)));
        assert_eq!(dir.take_marker(), None);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn an_intended_end_leaves_nothing_for_the_next_start() {
        let dir = CrashDir::new(temp("intended"));
        std::fs::create_dir_all(dir.path()).unwrap();
        // The isolation switch, Quit and a relaunch: in use, then
        // `mark_running(false)` before the process ends itself.
        running_marker(&dir, true, false, || (7, 100));
        running_marker(&dir, false, false, || (7, 100));
        // onStop came first and the event loop is behind: no new marker.
        running_marker(&dir, true, true, || (7, 100));
        assert_eq!(dir.take_marker(), None);
        assert!(plan_startup(None, &[], false, false, |_| false).is_empty());
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn ordinary_ends_on_android_11_never_say_crashed() {
        let marker = Marker { pid: 7, start: 100 };
        let record = |reason, importance, description: &str| ExitRecord { ts_ms: 200_000, pid: 7, reason, importance, description: description.into(), ..Default::default() };
        let verdict = |m: Option<&Marker>, r: ExitRecord| plan_startup(m, &[r], false, false, |_| false)[0].1;
        // Reason, what the bar adds, verdict for a kill in the foreground.
        for (reason, words, in_use) in [(10, "closed by the user or the system", Verdict::Note), (3, "low memory", Verdict::Banner), (2, "stopped by a signal", Verdict::Banner), (13, "closed by the system", Verdict::Banner), (9, "excessive resource use", Verdict::Banner)] {
            let r = record(reason, 100, "");
            assert_eq!(verdict(Some(&marker), r.clone()), in_use, "{reason}");
            // Backgrounded (marker gone, not visible): never the bar.
            assert_ne!(verdict(None, record(reason, 400, "")), Verdict::Banner, "{reason}");
            let text = format_exit_report("exit", &r, Some(&marker), "", "");
            assert!(text.contains(&format!("summary: closed unexpectedly ({words})\n")), "{text}");
            let said = report_words("exit", &text);
            assert_eq!(said[0], format!("RabbitHole closed unexpectedly ({words})"));
            assert_eq!(said.last().unwrap(), "Unexpected exit");
        }
        // A vendor killer in the background is a note.
        assert_eq!(verdict(Some(&marker), record(13, 400, "[UNKNOWN] o-kill(4010)")), Verdict::Note);
    }

    #[test]
    fn crashed_is_said_only_for_failures_of_the_app() {
        for kind in ["panic", "native"] {
            assert_eq!(report_words(kind, ""), ["RabbitHole crashed"]);
        }
        for reason in 4..=7 {
            let r = ExitRecord { reason, ..Default::default() };
            let text = format_exit_report("exit", &r, None, "", "");
            assert_eq!(report_words("exit", &text), ["RabbitHole crashed"], "{text}");
        }
        // Without a record, and with another run's crash in the full list.
        let other = format_exit_records(&[ExitRecord { reason: 4, ..Default::default() }]);
        let marker = Marker { pid: 7, start: 100 };
        let text = format_unexpected_report(&marker, 200, &other, "");
        assert!(text.contains("summary: closed unexpectedly\n"), "{text}");
        assert_eq!(report_words("unexpected", &text), ["RabbitHole closed unexpectedly", "Closed unexpectedly", "Unexpected exit"]);
    }

    #[test]
    fn ring_keeps_order_across_wraparound() {
        let ring = Ring::new();
        for i in 0..(RING_SLOTS + 10) {
            ring.push(i as u64, format_args!("e{i}"));
        }
        let snap = ring.snapshot();
        assert_eq!(snap.len(), RING_SLOTS);
        assert_eq!(snap[0], "+10ms e10");
        assert_eq!(snap[RING_SLOTS - 1], format!("+{}ms e{}", RING_SLOTS + 9, RING_SLOTS + 9));
        assert_eq!(ring.count(), RING_SLOTS + 10);
    }

    #[test]
    fn ring_truncates_long_entries_on_a_char_boundary() {
        let ring = Ring::new();
        ring.push(5, format_args!("{}", "é".repeat(200)));
        let snap = ring.snapshot();
        assert_eq!(snap.len(), 1);
        assert!(snap[0].len() <= SLOT_BYTES);
        assert!(snap[0].starts_with("+5ms é"));
        assert!(!snap[0].contains('\u{fffd}'));
    }

    #[test]
    fn fixed_buf_and_number_formatters() {
        let mut b = FixedBuf::<64>::new();
        b.push_bytes(b"a=");
        b.push_dec(0);
        b.push_bytes(b" b=");
        b.push_dec(18446744073709551615);
        b.push_bytes(b" c=");
        b.push_hex(0);
        b.push_bytes(b" d=");
        b.push_hex(0xdeadbeef12);
        assert_eq!(std::str::from_utf8(b.as_bytes()).unwrap(), "a=0 b=18446744073709551615 c=0x0 d=0xdeadbeef12");
        let mut t = FixedBuf::<4>::new();
        t.push_bytes(b"abcdef");
        assert_eq!(t.as_bytes(), b"abcd");
        let mut h = [0u8; 18];
        let n = fmt_hex(&mut h, u64::MAX);
        assert_eq!(&h[..n], b"0xffffffffffffffff");
    }

    #[test]
    fn static_buf_truncates() {
        let b = StaticBuf::<8>::new();
        b.set("héllo wörld");
        assert!(b.bytes().len() <= 8);
        assert!(std::str::from_utf8(b.bytes()).is_ok());
        b.set("ab");
        assert_eq!(b.bytes(), b"ab");
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(utc_text(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_stamp(1_796_652_189), "20261207-140309");
        assert_eq!(utc_stamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn report_has_the_required_sections() {
        let frames = vec!["pc 0x1234 librabbithole.so+0x34".to_string()];
        let urls = vec!["https://example.test/".to_string()];
        let events = vec!["+1ms tap 1,2".to_string()];
        let text = format_report(&Report {
            kind: "panic",
            unix_secs: 0,
            version: "1.2.3",
            revision: "abcd1234",
            device: "Android 14 (SDK 34), Maker Model",
            thread: "main",
            message: "boom",
            location: "a.rs:1:2",
            backtrace: "0: foo",
            frames: &frames,
            memory: "VmRSS 1kB, VmHWM 2kB",
            urls: &urls,
            events: &events,
        });
        for needle in ["RabbitHole crash report", "kind: panic", "1970-01-01", "version: 1.2.3 (abcd1234)", "device: Android 14", "thread: main", "message: boom", "location: a.rs:1:2", "--- backtrace ---", "--- frames ---", "pc 0x1234", "--- tabs ---", "https://example.test/", "--- events (oldest first) ---", "+1ms tap 1,2", "VmRSS"] {
            assert!(text.contains(needle), "missing {needle:?} in\n{text}");
        }
    }

    #[test]
    fn crash_names_are_validated_strictly() {
        for ok in ["crash-20261207-140309-panic.txt", "crash-20261207-140309-tab.txt", "crash-20261207-140309-exit.txt", "crash-20261207-140309-unexpected.txt", "crash-20261207-140309-note.txt", "crash-1796652189-native.txt"] {
            assert!(is_crash_name(ok), "{ok}");
        }
        for bad in ["../x", "crash-1-native.txt/../../x", "crash-20261207-140309-panic.txt/", "crash-../x-native.txt", "events-last.txt", "crash-20261207-140309-bogus.txt", "crash-2026-1-panic.txt", "crash--native.txt", "a/crash-1796652189-native.txt", "crash-1796652189-native.txt.read", "crash-20261207-140309-panic.txt\n"] {
            assert!(!is_crash_name(bad), "{bad}");
        }
    }

    #[test]
    fn rotation_keeps_the_five_newest_and_prunes_markers() {
        let dir = CrashDir::new(temp("rotate"));
        for i in 0..8u64 {
            let name = format!("crash-{}-native.txt", 1_700_000_000 + i);
            std::fs::write(dir.path().join(&name), format!("r{i}")).unwrap();
            set_mtime(&dir, &name, 1_700_000_000 + i);
        }
        dir.mark_read("crash-1700000000-native.txt");
        dir.rotate(KEEP_REPORTS);
        let names: Vec<String> = dir.list().into_iter().map(|f| f.name).collect();
        assert_eq!(names.len(), 5);
        assert_eq!(names[0], "crash-1700000007-native.txt");
        assert_eq!(names[4], "crash-1700000003-native.txt");
        assert!(!std::fs::read_to_string(dir.path().join(READ_LIST)).unwrap().contains("1700000000"));
    }

    #[test]
    fn unread_and_read_markers() {
        let dir = CrashDir::new(temp("read"));
        assert!(dir.write_report("crash-20261207-140309-panic.txt", "p", false));
        assert!(dir.write_report("crash-20261207-140310-tab.txt", "t", true));
        assert!(!dir.write_report("../evil.txt", "x", false));
        let unread: Vec<String> = dir.unread().into_iter().map(|f| f.name).collect();
        assert_eq!(unread, vec!["crash-20261207-140309-panic.txt"]);
        assert_eq!(dir.list().len(), 2);
        assert_eq!(dir.read("crash-20261207-140309-panic.txt").as_deref(), Some("p"));
        assert_eq!(dir.read("../x"), None);
        dir.mark_all_read();
        assert!(dir.unread().is_empty());
        dir.delete_all();
        assert!(dir.list().is_empty());
    }

    #[test]
    fn startup_banner_expires_native_and_utc_reports_at_one_day() {
        let occurred = 1_796_652_189;
        for (kind, name) in [
            ("native", "crash-1796652189-native.txt"),
            ("panic", "crash-20261207-140309-panic.txt"),
        ] {
            let dir = CrashDir::new(temp(kind));
            std::fs::write(dir.path().join(name), kind).unwrap();
            assert_eq!(dir.banner_report(occurred - 1), None);
            assert_eq!(dir.banner_report(occurred).as_deref(), Some(name));
            assert_eq!(dir.banner_report(occurred + BANNER_AGE_SECS - 1).as_deref(), Some(name));
            assert_eq!(dir.banner_report(occurred + BANNER_AGE_SECS), None);
            assert_eq!(dir.banner_report(occurred + BANNER_AGE_SECS + 1), None);
            assert_eq!(dir.read(name).as_deref(), Some(kind));
            assert!(dir.list()[0].unread);
        }
    }

    #[test]
    fn importing_or_extending_an_old_report_does_not_restore_its_banner() {
        let dir = CrashDir::new(temp("banner-old-exit"));
        let now = 1_796_652_189;
        let old_exit = now - BANNER_AGE_SECS;
        let record = ExitRecord { ts_ms: old_exit as i64 * 1000, ..rec(10, 4, 100) };
        let names = run_startup(&dir, None, &[record], "", false);
        let [exit] = names.as_slice() else { panic!("expected one imported exit report") };
        assert_eq!(exit, &format!("crash-{}-exit.txt", utc_stamp(old_exit)));
        set_mtime(&dir, exit, now);

        let native = format!("crash-{}-native.txt", old_exit - 1);
        assert!(dir.write_report(&native, "native", false));
        assert!(dir.append(&native, " with exit details"));
        set_mtime(&dir, &native, now);

        assert_eq!(dir.banner_report(now), None);
        assert_eq!(dir.unread().len(), 2);
        assert!(dir.read(exit).unwrap().contains("reason: CRASH"));
        assert_eq!(dir.read(&native).as_deref(), Some("native with exit details"));
    }

    #[test]
    fn startup_banner_ignores_read_reports_and_quiet_notes() {
        let dir = CrashDir::new(temp("banner-read"));
        let now = 1_798_804_800; // 2027-01-01 12:00:00 UTC
        let stamp = utc_stamp(now);
        assert!(dir.write_report(&format!("crash-{stamp}-exit.txt"), "already read", true));
        assert!(dir.write_report(&format!("crash-{stamp}-note.txt"), "quiet note", false));
        assert_eq!(dir.banner_report(now), None);

        // A five-digit year can sort inside this window's UTC strings.
        assert!(dir.write_report("crash-577239782400-native.txt", "far future", false));
        assert_eq!(dir.banner_report(now), None);
        assert_eq!(dir.list().len(), 3);
    }

    #[test]
    fn banner_copy_keeps_the_startup_selection() {
        use super::super::snapshots::{headless_app, lock};

        let _lock = lock();
        let dir = CrashDir::new(temp("banner-copy"));
        let now = 1_796_652_189;
        let occurred = now - BANNER_AGE_SECS + 2;
        let selected = format!("crash-{}-panic.txt", utc_stamp(occurred));
        let older = format!("crash-{}-native.txt", occurred - 1);
        assert!(dir.write_report(&selected, "original banner", false));
        assert!(dir.write_report(&older, "old native report", false));
        set_mtime(&dir, &selected, now - 1);
        set_mtime(&dir, &older, now);

        let mut app = headless_app("crash-banner-copy");
        app.clipboard_test = Some(Ok(Vec::new()));
        app.crash_banner = dir.banner_report(now);
        assert_eq!(app.crash_banner.as_deref(), Some(selected.as_str()));
        assert!(app.crash_bar().is_some());

        assert_eq!(dir.banner_report(now + 2), None);
        let later = format!("crash-{}-native.txt", now + 2);
        assert!(dir.write_report(&later, "new native report", false));
        assert_eq!(dir.banner_report(now + 2).as_deref(), Some(later.as_str()));
        app.copy_banner_report(&dir);
        assert_eq!(app.clipboard_test, Some(Ok(vec!["original banner".to_string()])));
    }

    #[test]
    fn panic_before_a_signal_is_attached_to_the_native_report() {
        let dir = CrashDir::new(temp("attach"));
        std::fs::write(dir.panic_last_path(), "the panic").unwrap();
        let pf = std::fs::File::options().write(true).open(dir.panic_last_path()).unwrap();
        pf.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)).unwrap();
        std::fs::write(dir.path().join("crash-1700000003-native.txt"), "native").unwrap();
        set_mtime(&dir, "crash-1700000003-native.txt", 1_700_000_003);
        assert_eq!(dir.attach_panic_to_native().as_deref(), Some("crash-1700000003-native.txt"));
        let text = dir.read("crash-1700000003-native.txt").unwrap();
        assert!(text.starts_with("native") && text.contains("the panic"));
        assert!(!dir.panic_last_path().exists());
    }

    #[test]
    fn exit_records_merge_or_create() {
        let dir = CrashDir::new(temp("exit"));
        std::fs::write(dir.path().join("crash-1700000000-native.txt"), "native").unwrap();
        set_mtime(&dir, "crash-1700000000-native.txt", 1_700_000_000);
        assert_eq!(dir.merge_exit(1_700_000_010, "exit info").as_deref(), Some("crash-1700000000-native.txt"));
        assert!(dir.read("crash-1700000000-native.txt").unwrap().contains("exit info"));
        let created = dir.merge_exit(1_700_100_000, "later exit").unwrap();
        assert!(created.ends_with("-exit.txt"));
        assert_eq!(dir.unread().len(), 2);
    }

    #[test]
    fn frame_walk_follows_a_valid_chain_and_stops_on_bad_links() {
        #[repr(align(16))]
        struct Stack([usize; 16]);
        let mut st = Stack([0; 16]);
        let base = st.0.as_ptr() as usize;
        // frame at +0 -> frame at +32 -> frame at +64 -> end (fp 0)
        st.0[0] = base + 32;
        st.0[1] = 0x1111;
        st.0[4] = base + 64;
        st.0[5] = 0x2222;
        st.0[8] = 0;
        st.0[9] = 0x3333;
        let mut out = [0usize; 8];
        let n = unsafe { walk_frames(base, base, &mut out) };
        assert_eq!(&out[..n], &[0x1111, 0x2222, 0x3333]);
        // A link going backwards stops the walk.
        st.0[4] = base;
        let n = unsafe { walk_frames(base, base, &mut out) };
        assert_eq!(n, 2);
        // A misaligned start gives nothing.
        assert_eq!(unsafe { walk_frames(base + 8, base, &mut out) }, 0);
    }

    fn rec(pid: i32, reason: i32, importance: i32) -> ExitRecord {
        ExitRecord { ts_ms: 1_700_000_000_000 + pid as i64 * 1000, pid, reason, importance, description: "d".into(), ..Default::default() }
    }

    #[test]
    fn exit_reasons_are_filtered() {
        for r in [8, 10, 11, 16] {
            assert!(!exit_reason_interesting(r), "{r}");
        }
        for r in [0, 1, 2, 3, 13, 14, 15, 99] {
            assert!(exit_reason_interesting(r), "{r}");
        }
        assert_eq!(reason_name(0), "UNKNOWN");
        assert_eq!(reason_name(99), "UNKNOWN");
        assert_eq!(reason_name(13), "OTHER");
    }

    #[test]
    fn planner_decides_banner_note_or_ignore() {
        let m = Marker { pid: 10, start: 1_700_000_000 };
        let none = |_: u64| false;
        let plan = |m: Option<&Marker>, r: &[ExitRecord]| plan_startup(m, r, false, false, none);
        // (a) marker pid matches a SIGNALED record: visible banner, cached note
        assert_eq!(plan(Some(&m), &[rec(10, 2, 100)]), vec![(0, Verdict::Banner)]);
        assert_eq!(plan(Some(&m), &[rec(10, 2, 400)]), vec![(0, Verdict::Note)]);
        assert_eq!(plan(Some(&m), &[rec(10, 3, 400)]), vec![(0, Verdict::Note)]);
        // CRASH at 400 stays a banner; unknown importance falls back to the marker
        assert_eq!(plan(Some(&m), &[rec(10, 4, 400)]), vec![(0, Verdict::Banner)]);
        assert_eq!(plan(Some(&m), &[rec(10, 13, 0)]), vec![(0, Verdict::Banner)]);
        // a deliberate self exit (status 0) is ignored
        assert_eq!(plan(Some(&m), &[rec(10, 1, 100)]), vec![(0, Verdict::Ignore)]);
        // (b) USER_REQUESTED with the marker: quiet note; (c) without: ignored
        assert_eq!(plan(Some(&m), &[rec(10, 10, 100)]), vec![(0, Verdict::Note)]);
        assert_eq!(plan(None, &[rec(10, 10, 100)]), vec![(0, Verdict::Ignore)]);
        // (d) LOW_MEMORY in the background: note; (e) visible: banner
        assert_eq!(plan(None, &[rec(11, 3, 400)]), vec![(0, Verdict::Note)]);
        assert_eq!(plan(None, &[rec(11, 3, 100)]), vec![(0, Verdict::Banner)]);
        // (f) a severe reason is a banner at any importance
        assert_eq!(plan(None, &[rec(11, 5, 400)]), vec![(0, Verdict::Banner)]);
        // (g) OTHER with the marker: banner while visible, note in the background
        assert_eq!(plan(Some(&m), &[rec(10, 13, 100)]), vec![(0, Verdict::Banner)]);
        assert_eq!(plan(Some(&m), &[rec(10, 13, 400)]), vec![(0, Verdict::Note)]);
        // (h) marker, no record, nothing written: "unexpected"; (i) covered: nothing
        assert_eq!(plan(Some(&m), &[]), vec![(usize::MAX, Verdict::Banner)]);
        assert_eq!(plan(Some(&m), &[rec(11, 3, 400)]), vec![(0, Verdict::Note), (usize::MAX, Verdict::Banner)]);
        assert!(plan_startup(Some(&m), &[], false, false, |s| s == 1_700_000_000).is_empty());
        // (j) the first scan only looks at the newest record
        assert_eq!(plan_startup(None, &[rec(12, 2, 100), rec(11, 2, 100)], true, false, none), vec![(0, Verdict::Banner)]);
        assert_eq!(plan(None, &[rec(12, 2, 100), rec(11, 2, 100)]).len(), 2);
    }

    #[test]
    fn update_and_older_launches_do_not_raise_the_banner() {
        // rec(pid) ends at 1_700_000_000 + pid seconds.
        let m = Marker { pid: 10, start: 1_700_000_000 };
        let none = |_: u64| false;
        // an update since the last run: marker-only banner and non-severe records are quiet
        assert!(plan_startup(Some(&m), &[], false, true, none).is_empty());
        assert_eq!(plan_startup(Some(&m), &[rec(10, 2, 100)], false, true, none), vec![(0, Verdict::Ignore)]);
        assert_eq!(plan_startup(Some(&m), &[rec(10, 13, 100)], false, true, none), vec![(0, Verdict::Ignore)]);
        // a genuine crash of the previous launch still raises it
        assert_eq!(plan_startup(Some(&m), &[rec(10, 4, 100)], false, false, none), vec![(0, Verdict::Banner)]);
        assert_eq!(plan_startup(Some(&m), &[rec(10, 5, 100)], false, true, none), vec![(0, Verdict::Banner)]);
        // a record that ended before the marker's run started is an older launch
        let later = Marker { pid: 20, start: 1_700_000_100 };
        assert_eq!(plan_startup(Some(&later), &[rec(12, 4, 100), rec(20, 4, 100)], false, false, none), vec![(0, Verdict::Ignore), (1, Verdict::Banner)]);
        // package stamps
        assert!(package_changed(Some("5:100"), Some("5:200")));
        assert!(package_changed(Some("5:100"), Some("6:100")));
        assert!(!package_changed(Some("5:100"), Some("5:100")));
        assert!(!package_changed(None, Some("5:100")));
        assert!(!package_changed(Some("5:100"), None));
        let dir = CrashDir::new(temp("stamp"));
        assert_eq!(dir.package_stamp(), None);
        dir.set_package_stamp("5:100");
        assert_eq!(dir.package_stamp().as_deref(), Some("5:100"));
    }

    #[test]
    fn oem_background_kill_is_a_quiet_note() {
        let m = Marker { pid: 4010, start: 1_700_000_000 };
        let mut r = rec(4010, 13, 400);
        r.description = "[UNKNOWN] o-kill(4010)".into();
        r.rss_kb = 91_000;
        assert_eq!(plan_startup(Some(&m), &[r.clone()], false, false, |_| false), vec![(0, Verdict::Note)]);
        let text = format_exit_report("note", &r, Some(&m), "", "");
        assert!(text.contains("foreground at exit: no (importance 400; stale in-use marker)"), "{text}");
        assert!(text.contains("classified: closed by the system in the background (not a crash)"), "{text}");
        assert!(!text.contains("yes (marker present)"));
        // A visible record keeps the old wording and has no classification.
        let v = format_exit_report("exit", &rec(4010, 13, 100), Some(&m), "", "");
        assert!(v.contains("foreground at exit: yes (marker present)") && !v.contains("classified:"), "{v}");
    }

    #[test]
    fn marker_round_trip_and_garbage() {
        let dir = CrashDir::new(temp("marker"));
        assert_eq!(dir.take_marker(), None);
        dir.write_marker(4242, 1_700_000_000);
        assert!(dir.path().join(MARKER).exists());
        // The marker names the build that wrote it (an update replaces it).
        assert_eq!(dir.marker_build(), Some(version_label()));
        assert_eq!(dir.take_marker(), Some(Marker { pid: 4242, start: 1_700_000_000 }));
        assert!(!dir.path().join(MARKER).exists());
        dir.write_marker(1, 2);
        dir.clear_marker();
        assert_eq!(dir.take_marker(), None);
        std::fs::write(dir.path().join(MARKER), "garbage\u{0}").unwrap();
        assert_eq!(dir.take_marker(), None);
        assert!(!dir.path().join(MARKER).exists());
        assert!(!is_crash_name(MARKER));
    }

    #[test]
    fn notes_rotate_separately_and_never_take_a_merge() {
        let dir = CrashDir::new(temp("notes"));
        for i in 0..7u64 {
            let name = format!("crash-20261207-1403{i:02}-note.txt");
            assert!(dir.write_report(&name, "n", true));
            set_mtime(&dir, &name, 1_700_000_000 + i);
        }
        for i in 0..3u64 {
            let name = format!("crash-20261207-1404{i:02}-exit.txt");
            assert!(dir.write_report(&name, "e", false));
            set_mtime(&dir, &name, 1_600_000_000 + i);
        }
        dir.rotate(KEEP_REPORTS);
        let list = dir.list();
        assert_eq!(list.iter().filter(|f| f.kind == "note").count(), 5);
        assert_eq!(list.iter().filter(|f| f.kind == "exit").count(), 3);
        assert!(dir.unread().iter().all(|f| f.kind == "exit"));
        // a note near the exit time is not extended by a merge
        let made = dir.merge_exit(1_700_000_003, "exit info").unwrap();
        assert!(made.ends_with("-exit.txt"));
        assert!(list.iter().filter(|f| f.kind == "note").all(|f| !dir.read(&f.name).unwrap().contains("exit info")));
    }

    #[test]
    fn startup_writes_reports_with_state_and_all_records() {
        let dir = CrashDir::new(temp("startup"));
        let m = Marker { pid: 10, start: 1_700_000_000 };
        let state = "origin: https://example.org\nnav start https://example.org/a/b?q=1#x\nmemory: VmRSS 1kB, VmHWM 2kB\n";
        let recs = [rec(10, 13, 100), rec(9, 3, 400), rec(8, 10, 100)];
        dir.set_exit_seen(0);
        let names = run_startup(&dir, Some(m), &recs, state, false);
        assert_eq!(names.len(), 2);
        assert_eq!(dir.exit_seen(), Some(recs[0].ts_ms));
        let unread = dir.unread();
        assert_eq!(unread.len(), 1);
        let text = dir.read(&unread[0].name).unwrap();
        assert!(text.contains("kind: exit") && text.contains("reason: OTHER (13)") && text.contains("foreground at exit: yes (marker present)"));
        assert!(text.contains("--- process exit records since the last start (unfiltered) ---") && text.contains("USER_REQUESTED (10)"));
        assert!(text.contains("nav start https://example.org") && !text.contains("/a/b") && text.contains("VmHWM 2kB"));
        assert!(dir.list().iter().any(|f| f.kind == "note" && !f.unread));
        // seen: nothing new next time, and the marker-only path writes "unexpected"
        assert!(run_startup(&dir, None, &recs, state, false).is_empty());
        let names = run_startup(&dir, Some(m), &[], state, false);
        assert!(names[0].ends_with("-unexpected.txt"));
        let t = dir.read(&names[0]).unwrap();
        assert!(t.contains("kind: unexpected") && t.contains("none recorded") && t.contains("session start:") && t.contains("(none)"));
    }

    #[test]
    fn a_late_exit_record_completes_an_unexpected_report() {
        let dir = CrashDir::new(temp("late-exit"));
        let m = Marker { pid: 31426, start: 1_700_000_000 };
        let names = run_startup(&dir, Some(m), &[], "", false);
        assert!(names[0].ends_with("-unexpected.txt"));
        // Nothing yet for that process: the report stays as it is.
        assert!(late_exit_text(&[rec(99, 13, 400)], 31426).is_none());
        let mut r = rec(31426, 6, 100);
        r.trace = Some("\"main\" prio=5 tid=1 Blocked".into());
        let text = late_exit_text(&[rec(99, 13, 400), r], 31426).expect("record of that pid");
        assert!(dir.append(&names[0], &text));
        let t = dir.read(&names[0]).unwrap();
        assert!(t.contains("recorded after this report") && t.contains("pid: 31426") && t.contains("reason: ANR (6)") && t.contains("tid=1 Blocked"), "{t}");
    }

    #[test]
    fn the_previous_process_log_keeps_the_last_lines_without_urls() {
        let log = "--------- beginning of main\n1 a\n2 b https://example.test/secret?q=1\n\n3 FATAL EXCEPTION: main\n";
        let t = previous_log_text(log, 2);
        assert!(t.contains("3 FATAL EXCEPTION: main") && t.contains("2 b") && !t.contains("1 a") && !t.contains("beginning of") && !t.contains("secret"), "{t}");
        assert!(previous_log_text("", 5).contains("(none)"));
    }

    #[test]
    fn exit_record_block_lists_every_field() {
        let mut r = rec(7, 13, 400);
        r.status = 3;
        r.pss_kb = 5;
        r.rss_kb = 6;
        let t = format_exit_records(&[r]);
        for want in ["pid: 7", "reason: OTHER (13)", "status: 3", "importance: 400", "pss: 5 kB", "rss: 6 kB", "description: d"] {
            assert!(t.contains(want), "{want}");
        }
        assert!(format_exit_records(&[]).contains("(none)"));
    }

    #[test]
    fn origins_and_redaction() {
        assert_eq!(url_origin("https://user:pw@example.org:8443/a?b#c"), "https://example.org:8443");
        assert_eq!(url_origin("http://example.org"), "http://example.org");
        assert_eq!(url_origin("about:crashes?kill"), "about:");
        assert_eq!(url_origin("data:text/html,<p>x"), "data:");
        assert_eq!(url_origin("blob:https://example.org/uuid"), "blob:");
        assert_eq!(url_origin(""), "");
        let t = "nav start https://example.org/a?b=1\nnav commit tab=0 (https://example.org/x)\nopen data:text/html,secret blob:https://example.org/id\nplain text\n";
        let r = redact_urls(t);
        assert_eq!(r, "nav start https://example.org\nnav commit tab=0 (https://example.org\nopen data:… blob:…\nplain text\n");
        assert_eq!(hwm_kb("VmRSS 100kB, VmHWM 820000kB"), Some(820000));
        assert_eq!(hwm_kb(""), None);
    }

    #[test]
    fn triggers_match_exact_text_only() {
        assert_eq!(trigger_for("about:crashes?panic"), Some(Trigger::Panic));
        assert_eq!(trigger_for("about:crashes?segv"), Some(Trigger::Segv));
        assert_eq!(trigger_for("about:crashes?kill"), Some(Trigger::Kill));
        assert_eq!(trigger_for("about:crashes?exit"), Some(Trigger::Exit));
        assert_eq!(trigger_for("about:crashes?panic "), None);
        assert_eq!(trigger_for("about:crashes"), None);
        assert_eq!(signal_name(11), "SIGSEGV");
    }
}
