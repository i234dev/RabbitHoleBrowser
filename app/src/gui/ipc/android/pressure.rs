//! The isolated service receives its own memory warnings. A Binder or UI
//! callback must never wait for the renderer's tab, grant or channel locks.

use jni::{objects::JClass, EnvUnowned};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static PENDING: AtomicBool = AtomicBool::new(false);
const INTERVAL: Duration = Duration::from_secs(5);

/// Consume at most one warning per interval on the existing sampler thread.
/// Repeated callbacks during a trim leave a single pending request.
pub(super) fn take(last: &mut Option<Instant>) -> bool {
    if last.is_some_and(|t| t.elapsed() < INTERVAL) || !PENDING.swap(false, Ordering::SeqCst) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

/// The time until a warning that came too soon after the last one can be
/// consumed. (One that finds no tab waits for the first task of the next.)
pub(super) fn due(last: Option<Instant>) -> Option<Duration> {
    let left = INTERVAL.saturating_sub(last?.elapsed());
    PENDING.load(Ordering::SeqCst).then_some(left)
}

#[no_mangle]
pub extern "system" fn Java_dev_i234_rabbithole_IsolatedRenderer_notifyMemoryPressure<'l>(
    _env: EnvUnowned<'l>,
    _class: JClass<'l>,
) {
    PENDING.store(true, Ordering::SeqCst);
    // (Takes no lock and does not wait.)
    crate::gui::content::hang::RENDERER.wake();
}
