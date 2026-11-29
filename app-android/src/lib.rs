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

mod fallback;

use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Mutex;

use winit::platform::android::activity::AndroidApp;

/// Same allocator as the desktop binary.
#[global_allocator]
static ALLOC: rabbithole_js::alloc::RhAlloc = rabbithole_js::alloc::RhAlloc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The text of the last panic (shown on the fallback screen).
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
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("RabbitHole"),
    );
    log::info!("RabbitHole {VERSION} starting (Android SDK {})", AndroidApp::sdk_version());

    let data = app.internal_data_path().unwrap_or_else(|| PathBuf::from("/data/local/tmp/rabbithole"));
    let crash_file = data.join("last-crash.txt");
    install_panic_hook(crash_file.clone());
    setup_environment(&data);

    gui::android::set_app(app.clone());
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| gui::run(Vec::new(), gui::GuiOptions::default())));
    let error = match result {
        Ok(Ok(())) => {
            log::info!("RabbitHole exited normally");
            return;
        }
        Ok(Err(e)) => format!("RabbitHole could not start:\n{e}"),
        Err(_) => {
            let msg = LAST_PANIC.lock().ok().and_then(|g| g.clone()).unwrap_or_else(|| "unknown panic".into());
            format!("RabbitHole crashed:\n{msg}")
        }
    };
    log::error!("{error}");
    let _ = std::fs::write(&crash_file, &error);
    fallback::show_error(&app, &error);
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
    // First version: the JavaScript interpreter only (the AArch64
    // baseline compiler is not validated on Android yet).
    std::env::set_var("RABBITHOLE_JIT", "off");
    std::env::set_var("HOME", data);
    std::env::set_var("TMPDIR", &tmp);
    log::info!("profile: {}", profile.display());
}

fn install_panic_hook(crash_file: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(non-string panic)".into());
        let location = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = format!("thread '{thread}' panicked at {location}:\n{payload}");
        log::error!("{msg}");
        let bt = std::backtrace::Backtrace::force_capture();
        log::error!("{bt}");
        if let Ok(mut g) = LAST_PANIC.lock() {
            *g = Some(msg.clone());
        }
        let _ = std::fs::write(&crash_file, format!("{msg}\n\n{bt}"));
    }));
}
