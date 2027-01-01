//! RabbitHole for Android: the desktop GUI (`app/src/gui`) running in a
//! NativeActivity through winit, drawing with softbuffer into the
//! activity's window. Touch, the soft keyboard, the back key and the
//! surface lifecycle are handled in `gui/android.rs`.
//!
//! The crate is empty on every other platform, so the desktop builds of
//! the workspace are unaffected.
#![cfg(target_os = "android")]
#![allow(dead_code)]

#[path = "../../app/src/autocookies.rs"]
mod autocookies;
#[path = "../../app/src/bookmarks.rs"]
mod bookmarks;
#[path = "../../app/src/gui/mod.rs"]
mod gui;
#[path = "../../app/src/history.rs"]
mod history;
#[path = "../../app/src/profile.rs"]
mod profile;
#[path = "../../app/src/scripting.rs"]
mod scripting;
#[path = "../../app/src/settings.rs"]
mod settings;
#[path = "../../app/src/system_paths.rs"]
mod system_paths;

mod fallback;
mod lab;

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Mutex;

use winit::platform::android::activity::AndroidApp;

/// Same allocator as the desktop binary.
#[global_allocator]
static ALLOC: rabbithole_js::alloc::RhAlloc = rabbithole_js::alloc::RhAlloc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Short text for last-crash.txt. The full report comes from the hook
/// in `gui/crash_native.rs`.
static LAST_PANIC: Mutex<Option<String>> = Mutex::new(None);

/// `android_main` runs on a thread android-activity spawns with the
/// default stack size, before any of our code. The desktop GUI runs on
/// the main thread (8 MiB), so raise the default for threads spawned
/// without an explicit size: std reads RUST_MIN_STACK on first spawn,
/// and this constructor runs when the library is loaded.
#[used]
#[link_section = ".init_array"]
static RAISE_STACK: extern "C" fn() = {
    extern "C" fn raise() {
        if std::env::var_os("RUST_MIN_STACK").is_none() {
            std::env::set_var("RUST_MIN_STACK", (32usize << 20).to_string());
        }
    }
    raise
};

#[no_mangle]
fn android_main(app: AndroidApp) {
    // Cover initialization and the startup error screen as well as winit.
    // Once the browser thread unwinds there may be no window or event
    // loop left. Keeping the Java activity alive then gives a black screen.
    if let Err(_panic) = std::panic::catch_unwind(AssertUnwindSafe(|| run_browser(app))) {
        // Even a failed report must end the process. Keep both payloads
        // alive until _exit since a panic payload's destructor can panic.
        let _report = std::panic::catch_unwind(finish_browser_panic);
        // SAFETY: the report and restart guard have been written synchronously.
        // Skip teardown of the damaged process and its other threads. Status
        // zero avoids a second report for Android's EXIT_SELF record.
        unsafe { libc::_exit(0) }
    }
}

fn finish_browser_panic() {
    let Some(dir) = gui::crash::global_dir() else { return };
    let reported = gui::crash_native::promote_panic(&gui::crash_native::thread_label());
    if let Some(data) = dir.path().parent() {
        let msg = LAST_PANIC.try_lock().ok().and_then(|g| g.clone()).unwrap_or_else(|| "unknown panic".into());
        let _ = std::fs::write(data.join("last-crash.txt"), format!("RabbitHole crashed:\n{msg}"));
    }
    // (A private window opens nothing by itself.)
    if !lab::enabled() && gui::crash::recovery::record_panic(dir) && reported && !gui::crash::private_window() {
        gui::android::schedule_restart();
    }
}

fn run_browser(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("RabbitHole"),
    );
    log::info!("RabbitHole {VERSION} starting (Android SDK {})", AndroidApp::sdk_version());
    if let Some(mode) = lab::preview_mode() {
        log::info!("android preview pid={} mode={mode} scrollstats=property", std::process::id());
    }

    let data = app.internal_data_path().unwrap_or_else(|| PathBuf::from("/data/local/tmp/rabbithole"));
    let crash_file = data.join("last-crash.txt");
    gui::crash_native::install(&data, &LAST_PANIC);
    setup_environment(&data);
    if !lab::preview() {
        script_log_to_logcat();
    }
    gui::crash_native::startup_scan(&app);

    gui::android::set_app(app.clone());
    let error = match start_gui() {
        Ok(()) => {
            log::info!("RabbitHole exited normally");
            return;
        }
        Err(e) => format!("RabbitHole could not start:\n{e}"),
    };
    if gui::crash::private_window() {
        fallback::show_error(&app, "The private window closed unexpectedly.");
        return;
    }
    if lab::preview() {
        log::error!("Browser startup failed. See the local crash report.");
    } else {
        log::error!("{error}");
    }
    let _ = std::fs::write(&crash_file, &error);
    fallback::show_error(&app, &error);
}

fn start_gui() -> Result<(), String> {
    lab::configure_browser();
    if let Some(internal) = gui::android::app().and_then(|app| app.internal_data_path()) {
        profile::PrivateProfile::clean_android_windows(&internal)
            .map_err(|e| format!("Could not clear previous private windows ({:?})", e.kind()))?;
    }
    let urls = lab::initial_urls().map_err(|e| format!("Android lab controls failed: {e}"))?;
    gui::run(urls, gui::GuiOptions::default())
}

/// Profile, temporary files and HOME live in the app's private storage.
fn setup_environment(data: &std::path::Path) {
    let _ = std::fs::create_dir_all(data);
    let profile = data.join("profile");
    let tmp = data.join("tmp");
    let _ = std::fs::create_dir_all(&profile);
    let _ = std::fs::create_dir_all(&tmp);
    if std::env::var_os("RABBITHOLE_PROFILE").is_none() {
        std::env::set_var("RABBITHOLE_PROFILE", &profile);
    }
    std::env::set_var("HOME", data);
    std::env::set_var("TMPDIR", &tmp);
    log::info!("profile: {}", profile.display());
}

/// With `setprop debug.rabbithole.jslog 1`, page console messages and fetch
/// diagnostics (`RH_JS_LOG`, `RH_DEBUG_FETCH`) go to logcat as `rh-js` lines:
/// stderr is redirected into a pipe that a thread forwards to the log.
fn script_log_to_logcat() {
    use std::io::{BufRead, BufReader};
    use std::os::fd::FromRawFd;
    extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
    }
    let mut buf = [0 as std::ffi::c_char; 92];
    // SAFETY: the name is NUL-terminated and `buf` is PROP_VALUE_MAX bytes.
    let n = unsafe { __system_property_get(c"debug.rabbithole.jslog".as_ptr(), buf.as_mut_ptr()) };
    if n != 1 || buf[0] as u8 != b'1' {
        return;
    }
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors `pipe` returns.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    // SAFETY: both descriptors are valid; fd 2 is replaced by the write end.
    unsafe {
        libc::dup2(fds[1], 2);
        libc::close(fds[1]);
    }
    std::env::set_var("RH_JS_LOG", "1");
    std::env::set_var("RH_DEBUG_FETCH", "1");
    std::env::set_var("RH_MEDIA_DEBUG", "1");
    // SAFETY: `fds[0]` is the read end of the pipe, owned by nothing else.
    let read = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let _ = std::thread::Builder::new().name("rh-js-log".into()).spawn(move || {
        for line in BufReader::new(read).lines().map_while(Result::ok) {
            if gui::crash::private_window() { continue; }
            log::info!("rh-js {}", line.chars().take(1500).collect::<String>());
        }
    });
}
