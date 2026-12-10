//! Memory diagnostics and trimming helpers (used on Android: the system
//! kills background processes that hold a lot of memory).
#![allow(dead_code)]

/// A `kB` value of `/proc/<what>` (Linux and Android).
fn proc_kb(file: &str, key: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|l| l.starts_with(key))?;
    line[key.len()..].trim().trim_end_matches("kB").trim().parse().ok()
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
    (m.uordblks, m.fordblks)
}

#[cfg(not(target_os = "android"))]
pub fn heap_in_use() -> (usize, usize) {
    (0, 0)
}

/// Hand freed allocator memory back to the OS (bionic `M_PURGE`).
pub fn purge() {
    #[cfg(target_os = "android")]
    {
        const M_PURGE: i32 = -101;
        // SAFETY: plain libc call.
        unsafe { mallopt(M_PURGE, 0) };
    }
}

/// Purge a moment from now, once threads that were told to free their
/// memory have done so.
pub fn purge_later() {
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

/// Android: most objects a script heap allocates between two collections.
#[cfg(target_os = "android")]
const GC_MAX_OBJECTS: usize = 150_000;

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
