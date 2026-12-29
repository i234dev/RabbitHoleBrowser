//! A fatal browser panic may request one fresh process. Keep that budget
//! separate from the session, the unread reports and Android's exit records.
//! Nothing here runs from a signal handler or from a renderer panic hook.

use super::CrashDir;
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Start {
    Ordinary,
    Restore,
    Park,
}

const MARKER: &str = "panic-restart";

/// Consume the previous panic's instruction once per process. The active
/// launch remembers it in memory even if opening the window itself fails.
fn take(dir: &CrashDir, build: &str, updated: bool) -> Start {
    let path = dir.path().join(MARKER);
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Start::Ordinary,
        Err(_) => return Start::Park,
    };
    if std::fs::remove_file(path).is_err() { return Start::Park; }
    if updated { return Start::Ordinary; }
    match text.split_once('\n') {
        Some(("restore" | "park", previous)) if !previous.is_empty() && previous != build => Start::Ordinary,
        Some(("restore", previous)) if previous == build => Start::Restore,
        _ => Start::Park,
    }
}

/// A retry that panics before the user has seen and interacted with the
/// window must neither relaunch itself nor reload the suspect page next time.
fn record(dir: &CrashDir, build: &str, start: Start, interacted: bool, visible: bool) -> bool {
    let retry = start == Start::Ordinary || interacted;
    let action = if retry { "restore" } else { "park" };
    let saved = rabbithole_engine::net::storage_io::atomic_write(&dir.path().join(MARKER), |file| {
        write!(file, "{action}\n{build}")
    });
    // With no durable guard the only safe restart is the user's next launch.
    retry && visible && saved.is_ok()
}

#[cfg(target_os = "android")]
mod launch {
    use super::{record, take, CrashDir, Start};
    use crate::gui::crash;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;

    static START: OnceLock<Start> = OnceLock::new();
    static PRESENTED: AtomicBool = AtomicBool::new(false);
    static INTERACTED: AtomicBool = AtomicBool::new(false);

    pub(crate) fn begin() {
        let _ = START.get_or_init(|| crash::global_dir().map_or(Start::Ordinary, |dir| {
            take(dir, &crash::version_label(), crash::updated_since_last_run())
        }));
    }

    pub(crate) fn start() -> Start {
        START.get().copied().unwrap_or(Start::Ordinary)
    }

    pub(crate) fn presented() {
        PRESENTED.store(true, Ordering::Release);
    }

    pub(crate) fn user_input() {
        if PRESENTED.load(Ordering::Acquire) {
            INTERACTED.store(true, Ordering::Release);
        }
    }

    pub(crate) fn record_panic(dir: &CrashDir) -> bool {
        let Some(&start) = START.get() else { return false };
        let visible = crash::HIDDEN.try_lock().is_ok_and(|hidden| !*hidden);
        record(dir, &crash::version_label(), start, INTERACTED.load(Ordering::Acquire), visible)
    }
}

#[cfg(target_os = "android")]
pub(crate) use launch::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn directory(name: &str) -> CrashDir {
        let path = std::env::temp_dir().join(format!("rh-retry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        CrashDir::new(path)
    }

    #[test]
    fn one_restart_then_user_launch_with_sleeping_tabs_until_interaction() {
        let dir = directory("repeat");
        let first = take(&dir, "one", false);
        assert_eq!(first, Start::Ordinary);
        assert!(record(&dir, "one", first, false, true));
        let retry = take(&dir, "one", false);
        assert_eq!(retry, Start::Restore);
        assert!(!record(&dir, "one", retry, false, true));
        for _ in 0..3 {
            let manual = take(&dir, "one", false);
            assert_eq!(manual, Start::Park);
            assert!(!record(&dir, "one", manual, false, true));
        }
        let manual = take(&dir, "one", false);
        assert!(record(&dir, "one", manual, true, true));
        assert_eq!(take(&dir, "one", false), Start::Restore);
        assert_eq!(take(&dir, "one", false), Start::Ordinary);
        let _ = std::fs::remove_dir_all(dir.path());
    }

    #[test]
    fn hidden_updates_and_missing_storage_cannot_force_a_restart() {
        let dir = directory("hidden");
        assert!(!record(&dir, "one", Start::Ordinary, true, false));
        assert_eq!(take(&dir, "one", false), Start::Restore);
        assert!(!record(&dir, "one", Start::Restore, false, true));
        assert_eq!(take(&dir, "two", false), Start::Ordinary);
        assert!(!record(&dir, "two", Start::Restore, false, true));
        assert_eq!(take(&dir, "two", true), Start::Ordinary);
        std::fs::write(dir.path().join(MARKER), "broken").unwrap();
        assert_eq!(take(&dir, "two", false), Start::Park);
        std::fs::create_dir(dir.path().join(MARKER)).unwrap();
        assert!(!record(&dir, "two", Start::Ordinary, true, true));
        assert_eq!(take(&dir, "two", false), Start::Park);
        let _ = std::fs::remove_dir_all(dir.path());
    }
}
