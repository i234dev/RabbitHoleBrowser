//! Memory diagnostics and trimming helpers (used on Android: the system
//! kills background processes that hold a lot of memory).
#![allow(dead_code)]

/// A `kB` value of `/proc/<what>` (Linux and Android).
fn proc_kb(file: &str, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    line[key.len()..].trim().trim_end_matches("kB").trim().parse().ok()
}

/// Can the system carry another page? (Unknown: yes.)
pub fn memory_left() -> bool {
    let kb = |key| proc_kb("/proc/meminfo", key);
    kb("MemAvailable:").zip(kb("MemTotal:")).is_none_or(|(left, all)| left > all / 16)
}

/// Resident set size of this process, in kB.
pub fn rss_kb() -> Option<u64> {
    proc_kb("/proc/self/status", "VmRSS:")
}

/// Threads in this process.
pub fn threads() -> Option<u64> {
    proc_kb("/proc/self/status", "Threads:")
}

/// Physical memory of the device, in kB.
pub fn total_ram_kb() -> Option<u64> {
    proc_kb("/proc/meminfo", "MemTotal:")
}

#[cfg(target_os = "android")]
#[repr(C)]
struct MallInfo {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
}

#[cfg(target_os = "android")]
extern "C" {
    fn mallinfo() -> MallInfo;
    fn mallopt(param: i32, value: i32) -> i32;
}

/// (bytes allocated by the program, bytes the allocator holds free).
#[cfg(target_os = "android")]
pub fn heap_in_use() -> (usize, usize) {
    // SAFETY: plain libc query.
    let m = unsafe { mallinfo() };
    (sane_mallinfo(m.uordblks), sane_mallinfo(m.fordblks))
}

/// The allocator derives some `mallinfo` fields by subtraction and can
/// report a transient negative value as a huge unsigned one (a "free" of
/// 17592186043267 MB in the log): treat anything past `isize::MAX` as zero.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn sane_mallinfo(v: usize) -> usize {
    if v > isize::MAX as usize {
        0
    } else {
        v
    }
}

#[cfg(not(target_os = "android"))]
pub fn heap_in_use() -> (usize, usize) {
    (0, 0)
}

static PURGE_REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many purges were requested in this process (tests, diagnostics).
pub fn purge_requests() -> u64 {
    PURGE_REQUESTS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Hand freed allocator memory back to the OS (bionic `M_PURGE`).
pub fn purge() {
    #[cfg(target_os = "android")]
    {
        const M_PURGE: i32 = -101;
        const M_DECAY_TIME: i32 = -100;
        // SAFETY: plain libc calls.
        unsafe {
            if mallopt(M_PURGE, 0) == 0 {
                // Android 9 and older (jemalloc) do not know M_PURGE: the call
                // does nothing and an idle process keeps its dirty pages (the
                // decay runs on allocation activity). Switching the decay time
                // off purges every arena at once; then decay goes back on.
                mallopt(M_DECAY_TIME, 0);
                mallopt(M_DECAY_TIME, 1);
            }
        }
    }
}

/// Purge a moment from now, once threads that were told to free their
/// memory have done so.
pub fn purge_later() {
    PURGE_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "android")]
    let _ = std::thread::Builder::new().name("purge".into()).spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        purge();
    });
}

/// Whether the heap census runs when a memory report is requested (it walks
/// the whole script heap, which takes long on a phone): on Android when
/// `debug.rabbithole.census` is 1, on desktop with `RH_MEM_LOG`.
pub fn census_enabled() -> bool {
    #[cfg(target_os = "android")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| system_property("debug.rabbithole.census") == "1")
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var_os("RH_MEM_LOG").is_some()
    }
}

/// One diagnostics line: logcat on Android (tag RabbitHole), stderr elsewhere.
pub fn log_line(line: &str) {
    #[cfg(target_os = "android")]
    log::info!("rh-mem {line}");
    #[cfg(not(target_os = "android"))]
    if std::env::var_os("RH_MEM_LOG").is_some() {
        eprintln!("rh-mem {line}");
    }
}

fn mb(bytes: usize) -> String {
    format!("{:.1}MB", bytes as f64 / 1048576.0)
}

/// Process-wide numbers.
pub fn process_line(label: &str) -> String {
    let (used, free) = heap_in_use();
    format!(
        "{label} proc rss={} heap_used={} heap_free={} threads={} live_pages={} live_realms={} mse={}",
        mb(rss_kb().unwrap_or(0) as usize * 1024),
        mb(used),
        mb(free),
        threads().unwrap_or(0),
        rabbithole_engine::LIVE_PAGES.load(std::sync::atomic::Ordering::Relaxed),
        rabbithole_engine::LIVE_REALMS.load(std::sync::atomic::Ordering::Relaxed),
        mb(rabbithole_engine::script::media_mse::buffered_bytes())
    )
}

pub fn fmt_mb(bytes: usize) -> String {
    mb(bytes)
}

/// Android: size the decoded-image budget and the decode limits from the
/// device's RAM (desktop keeps the engine defaults).
pub fn apply_device_limits(loader: &rabbithole_engine::Loader) {
    let ram = total_ram_kb().unwrap_or(4 * 1024 * 1024) as usize * 1024;
    let budget = (ram / 16).max(48 << 20);
    loader.set_image_cache_budget(Some(budget));
    rabbithole_gfx::image::set_default_decode_limits(2048 * 2048, 20 << 20);
    log_line(&format!("limits ram={} image_cache_budget={} max_pixels=2048x2048 max_animation=20.0MB", fmt_mb(ram), fmt_mb(budget)));
}

/// Android system property (empty when unset).
#[cfg(target_os = "android")]
pub(crate) fn system_property(name: &str) -> String {
    extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
    }
    let Ok(cname) = std::ffi::CString::new(name) else { return String::new() };
    let mut buf = [0 as std::ffi::c_char; 92];
    // SAFETY: `buf` is PROP_VALUE_MAX bytes and the call NUL-terminates it.
    let n = unsafe { __system_property_get(cname.as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return String::new();
    }
    buf[..n as usize].iter().map(|&c| c as u8 as char).collect()
}

/// Android, adb only: true once each time `debug.rabbithole.release` is set to
/// a new non-empty value (`adb shell setprop debug.rabbithole.release 1`, then
/// `2`, ...). The first reading after start only records the current value, and
/// the property is read at most once a second.
#[cfg(target_os = "android")]
pub(crate) fn debug_release_requested() -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static STATE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if state.as_ref().is_some_and(|(at, _)| now.duration_since(*at) < Duration::from_secs(1)) { return false; }
    let value = system_property("debug.rabbithole.release");
    let fire = !value.is_empty() && state.as_ref().is_some_and(|(_, last)| *last != value);
    *state = Some((now, value));
    fire
}

/// Android: most objects a script heap allocates between two collections.
#[cfg(target_os = "android")]
const GC_MAX_OBJECTS: usize = 150_000;

/// Android: most growth allowed on top of the usual between collections that
/// crowd (see `rabbithole_js::realm::set_gc_headroom_max`): a 256th of the
/// phone's memory, 32 MB at most; none when it cannot be read.
#[cfg(any(target_os = "android", test))]
fn gc_headroom_max(ram_kb: Option<u64>) -> isize {
    (ram_kb.unwrap_or(0) as isize * 1024 / 256).min(32 << 20)
}

/// Android: script threads use the size-class allocator unless
/// `debug.rabbithole.jspool` is 0 (system allocator, for comparison).
#[cfg(target_os = "android")]
pub fn choose_allocator() {
    // The size-class allocator is faster; trims give its free chunks back.
    let system = system_property("debug.rabbithole.jspool") == "0";
    if system {
        rabbithole_js::alloc::disable_size_classes();
    }
    // Collect script garbage sooner than on desktop.
    rabbithole_js::realm::set_gc_growth_divisor(4);
    // What a busy page may allocate on top while collections crowd, by the
    // memory of the phone.
    rabbithole_js::realm::set_gc_headroom_max(gc_headroom_max(total_ram_kb()));
    // Bound the garbage a busy page can pile up between cycles: the object
    // table (96 bytes a slot) keeps its size after a collection.
    rabbithole_js::realm::set_gc_max_objects(GC_MAX_OBJECTS);
    // Media Source video buffers: `debug.rabbithole.mse_mb` overrides the
    // budget (default: the engine's 150 MB).
    if let Ok(mb) = system_property("debug.rabbithole.mse_mb").parse::<usize>() {
        rabbithole_engine::script::media_mse::set_video_quota(mb << 20);
    }
    if system_property("debug.rabbithole.gctrace") == "1" {
        rabbithole_js::realm::set_gc_log(|line| log_line(line));
        // A process line every 3 s while tracing, to see what grows when.
        let _ = std::thread::Builder::new().name("memsample".into()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(3));
            log_line(&process_line("sample"));
        });
    }
    log_line(&format!("allocator: {} gc_growth=1/4 gc_max_objects={GC_MAX_OBJECTS}", if system { "system (debug.rabbithole.jspool=0)" } else { "size classes" }));
}

#[cfg(test)]
mod tests {
    use super::sane_mallinfo;

    #[test]
    fn collections_get_room_by_the_memory_of_the_phone() {
        let mb = |kb: u64| super::gc_headroom_max(Some(kb)) >> 20;
        assert_eq!((mb(3_768_036), mb(5_800_000), mb(16_000_000)), (14, 22, 32));
        assert_eq!(super::gc_headroom_max(None), 0);
    }

    #[test]
    fn wrapped_allocator_counters_read_as_zero() {
        assert_eq!(sane_mallinfo(8 << 20), 8 << 20);
        assert_eq!(sane_mallinfo(0), 0);
        // A small negative number seen as unsigned (what the log showed).
        assert_eq!(sane_mallinfo(0usize.wrapping_sub(1 << 20)), 0);
        assert_eq!(sane_mallinfo(usize::MAX), 0);
    }
}
