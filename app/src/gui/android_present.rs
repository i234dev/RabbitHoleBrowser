//! Android: write the composed window into the `ANativeWindow` buffer in one
//! pass. softbuffer's Android backend allocates and zeroes a window-sized
//! `Vec` per frame, then swaps channels byte by byte on present; at phone
//! resolutions that costs more than composing the page. Here the canvas rows
//! are swizzled straight into the locked buffer (`libandroid`, linked by the
//! NDK like `liblog`).
//!
//! The copy runs on a present thread. `ANativeWindow_lock` waits until the
//! compositor releases a window buffer (about once per display refresh),
//! and `ANativeWindow_unlockAndPost` flushes and queues it. On the UI thread
//! those waits held input and page messages for most of every frame. Two
//! canvas buffers circulate instead: the UI paints into the one it holds
//! while the present thread copies the other.
//!
//! - [`Presenter::finish`] hands the painted buffer over. A frame still
//!   waiting is replaced (only the newest is shown) and its buffer goes
//!   back to the UI; otherwise the UI gets a spare buffer, if any.
//! - [`Presenter::begin`] gives the UI a buffer again when it holds none,
//!   or arranges for a redraw as soon as the present thread returns one.
//!
//! The UI repaints every pixel of its canvas each frame (`App::paint`), so
//! the old contents of a returned buffer never show.

use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use rabbithole_engine::gfx::Canvas;
#[allow(unused_imports)]
use super::present_damage::{self, compose_region, DRect, Damage, DamageTracker};
use super::scrollstats::{self, C as Stat};

#[cfg(target_os = "android")]
pub use native::{present, threaded};
#[cfg(target_os = "android")]
pub(crate) use native::{end_cpu, thread_cpu};

#[cfg(target_os = "android")]
mod native {
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;
    use super::{compose_region, swizzle, DRect, Stat};
    use crate::gui::scrollstats;

    /// `ANativeWindow_Buffer`.
    #[repr(C)]
    struct NativeBuffer {
        width: i32,
        height: i32,
        /// Pixels per row.
        stride: i32,
        format: i32,
        bits: *mut c_void,
        reserved: [u32; 6],
    }

    /// `ARect`: the in/out dirty bounds of `ANativeWindow_lock`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ARect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "android")]
    extern "C" {
        pub(super) fn ANativeWindow_acquire(window: *mut c_void);
        pub(super) fn ANativeWindow_release(window: *mut c_void);
        fn ANativeWindow_lock(window: *mut c_void, out: *mut NativeBuffer, bounds: *mut ARect) -> i32;
        fn ANativeWindow_unlockAndPost(window: *mut c_void) -> i32;
    }

    const FORMAT_RGBA_8888: i32 = 1;
    const FORMAT_RGBX_8888: i32 = 2;

    /// CPU time of the calling thread, to tell waiting from work in the
    /// lock and post counters (only while the statistics are on).
    pub(crate) fn thread_cpu() -> Option<Duration> {
        if !scrollstats::on() {
            return None;
        }
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid out structure.
        (unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0)
            .then(|| Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }

    pub(crate) fn end_cpu(c: Stat, start: Option<Duration>) {
        if let (Some(a), Some(b)) = (start, thread_cpu()) {
            scrollstats::add(c, b.saturating_sub(a).as_micros() as u64);
        }
    }

    /// Copy the `cw x ch` canvas to (`origin`) of the `full`-sized window
    /// surface, `bg` elsewhere, and post it. False when the surface cannot
    /// be locked or has another format (the caller then uses softbuffer).
    ///
    /// With `dirty` (canvas pixels that differ from the frame posted before)
    /// only that rectangle is asked for and written. The system may return a
    /// larger one (after a buffer swap): the whole returned rectangle is then
    /// written from this canvas.
    ///
    /// # Safety
    /// `native` must be a live `ANativeWindow` for the whole call.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn present_to(native: *mut c_void, canvas: &[u32], cw: usize, ch: usize, full: (usize, usize), origin: (usize, usize), bg: u32, dirty: Option<DRect>) -> bool {
        if canvas.len() < cw * ch {
            return false;
        }
        let mut buf = NativeBuffer { width: 0, height: 0, stride: 0, format: 0, bits: std::ptr::null_mut(), reserved: [0; 6] };
        let mut bounds = dirty.map(|d| {
            // An unchanged canvas still posts one pixel.
            let d = if d.is_empty() { DRect { x: 0, y: 0, w: 1, h: 1 } } else { d };
            ARect {
                left: (origin.0 + d.x).min(full.0) as i32,
                top: (origin.1 + d.y).min(full.1) as i32,
                right: (origin.0 + d.right()).min(full.0) as i32,
                bottom: (origin.1 + d.bottom()).min(full.1) as i32,
            }
        });
        let st = scrollstats::start();
        let cpu = thread_cpu();
        // SAFETY: the caller keeps `native` alive; `buf` and `bounds` are valid in/out structures.
        let locked = unsafe { ANativeWindow_lock(native, &mut buf, bounds.as_mut().map_or(std::ptr::null_mut(), |b| b as *mut ARect)) };
        end_cpu(Stat::UiLockCpuUs, cpu);
        scrollstats::end(Stat::UiLockUs, st);
        if locked != 0 {
            return false;
        }
        let st = scrollstats::start();
        let ok = buf.bits as usize % 4 == 0
            && matches!(buf.format, FORMAT_RGBA_8888 | FORMAT_RGBX_8888)
            && buf.width as usize >= full.0
            && buf.height as usize >= full.1
            && buf.stride >= buf.width;
        if ok {
            let (fw, fh) = full;
            let stride = buf.stride as usize;
            // The rectangle the system wants written (the whole window when
            // none was given).
            let region = match bounds {
                Some(b) => (b.left.max(0) as usize, b.top.max(0) as usize, (b.right.max(0) as usize).min(fw), (b.bottom.max(0) as usize).min(fh)),
                None => (0, 0, fw, fh),
            };
            // SAFETY: the locked buffer has `height` rows of `stride` 4-byte
            // pixels at `bits`, and `full` fits inside it.
            let window = unsafe { std::slice::from_raw_parts_mut(buf.bits as *mut u32, stride * buf.height as usize) };
            compose_region(window, stride, (fw, fh), region, canvas, cw, ch, origin, swizzle(bg), swizzle);
            scrollstats::add(Stat::UiWinBytes, (region.2.saturating_sub(region.0) * region.3.saturating_sub(region.1) * 4) as u64);
        }
        scrollstats::end(Stat::UiCopyUs, st);
        let st = scrollstats::start();
        let cpu = thread_cpu();
        // SAFETY: the window was locked above.
        let posted = unsafe { ANativeWindow_unlockAndPost(native) } == 0;
        end_cpu(Stat::UiPostCpuUs, cpu);
        scrollstats::end(Stat::UiPostUs, st);
        scrollstats::count(Stat::UiPresented);
        ok && posted
    }

    pub(super) fn native_window(window: &Window) -> Option<*mut c_void> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AndroidNdk(h) = handle.as_raw() else { return None };
        Some(h.a_native_window.as_ptr())
    }

    /// Present on the UI thread.
    pub fn present(window: &Window, canvas: &[u32], cw: usize, ch: usize, full: (usize, usize), origin: (usize, usize), bg: u32) -> bool {
        let Some(native) = native_window(window) else { return false };
        // SAFETY: the window handle stays valid while `window` is borrowed.
        unsafe { present_to(native, canvas, cw, ch, full, origin, bg, None) }
    }

    /// Whether frames go through the present thread. For comparisons,
    /// `adb shell setprop debug.rabbithole.presentsync 1` presents on the
    /// UI thread instead (re-read every few seconds).
    pub fn threaded() -> bool {
        // The GPU presenter owns the window's surface: the UI thread must
        // not lock it.
        if crate::gui::gpu::enabled() {
            return true;
        }
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
        static SYNC: AtomicBool = AtomicBool::new(false);
        static CHECKED: AtomicU64 = AtomicU64::new(u64::MAX);
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let now = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = CHECKED.load(Relaxed);
        if last == u64::MAX || now.saturating_sub(last) >= 3000 {
            CHECKED.store(now, Relaxed);
            SYNC.store(crate::gui::memlog::system_property("debug.rabbithole.presentsync") == "1", Relaxed);
        }
        !SYNC.load(Relaxed)
    }
}

/// `0x00RRGGBB` canvas pixel to the buffer's R, G, B, X byte order.
#[inline]
fn swizzle(p: u32) -> u32 {
    (p.swap_bytes() >> 8) | 0xff00_0000
}

/// A reference that keeps the native window alive on the present thread
/// (`ANativeWindow_acquire` in [`Presenter::finish`], released on drop).
struct WindowRef(*mut c_void);

// SAFETY: an acquired ANativeWindow may be used and released from any
// thread. Only the present thread locks it while a job is in flight, and
// the UI drains the jobs before it presents itself or loses the window.
unsafe impl Send for WindowRef {}

impl Drop for WindowRef {
    fn drop(&mut self) {
        // SAFETY: the reference was acquired when the job was made.
        #[cfg(target_os = "android")]
        unsafe { native::ANativeWindow_release(self.0) };
        #[cfg(not(target_os = "android"))]
        let _ = self.0;
    }
}

/// One frame for the present thread.
struct Job {
    window: Option<WindowRef>,
    canvas: Vec<u32>,
    /// The paint `canvas` holds.
    holds: u64,
    size: (usize, usize),
    full: (usize, usize),
    origin: (usize, usize),
    bg: u32,
    /// What differs from the frame before it (`None`: everything), with the
    /// changes of any frame replaced before it was shown.
    dirty: Damage,
    /// The GPU presenter was wanted when the frame was queued.
    gpu: bool,
    /// Uncovers the window once this frame is posted.
    reveal: Option<fn()>,
    normal_post: Option<(i64, fn(i64))>,
    /// What the GPU draws of the page itself (the canvas holds only the chrome).
    scene: Option<super::gpu::ui::SceneJob>,
}

/// Copies a job to the window; false when nothing was posted.
type PresentFn = fn(&Job) -> bool;

/// What the present thread runs for each job.
trait Sink {
    /// Show the job; false when nothing was posted.
    fn present(&mut self, job: &Job) -> bool;
    /// The window is going away: give back anything tied to it.
    fn release(&mut self) {}
}

impl Sink for PresentFn {
    fn present(&mut self, job: &Job) -> bool {
        self(job)
    }
}

/// The CPU path, or the GPU one when asked for (Android).
#[cfg(target_os = "android")]
#[derive(Default)]
struct NativeSink(super::gpu::engine::Engine);

#[cfg(target_os = "android")]
impl Sink for NativeSink {
    fn present(&mut self, job: &Job) -> bool {
        let Some(window) = &job.window else { return false };
        let input = super::gpu::engine::FrameInput { window: window.0, canvas: &job.canvas, size: job.size, full: job.full, origin: job.origin, bg: job.bg, dirty: job.dirty, scene: job.scene.as_ref() };
        let cpu = |dirty: present_damage::Damage, canvas: &[u32]| {
            // The CPU path keeps its own opt-in for presenting with damage.
            let dirty = if present_damage::enabled() { dirty } else { None };
            // SAFETY: `window` holds a reference to the native window.
            unsafe { native::present_to(window.0, canvas, job.size.0, job.size.1, job.full, job.origin, job.bg, dirty) }
        };
        self.0.present(&input, job.gpu, cpu)
    }

    fn release(&mut self) {
        self.0.release();
    }
}

/// A canvas buffer and which paint it holds (see [`Presenter::holds`]).
type Painted = (Vec<u32>, u64);

#[derive(Default)]
struct Slots {
    /// The newest frame not yet taken by the present thread.
    pending: Option<Job>,
    /// Buffers the present thread finished with.
    spare: Vec<Painted>,
    /// The present thread is copying a frame.
    busy: bool,
    /// The UI wanted a buffer and got none: redraw once one is back.
    waiting: bool,
    /// A frame could not be posted (no surface, or another format): the UI
    /// presents the next one itself.
    failed: bool,
    /// The reveal of a frame that could not be posted, for the next one.
    reveal: Option<fn()>,
    /// The UI asks the present thread to give back whatever it holds of the
    /// native window (the GPU surface), before the window goes away.
    release_requested: bool,
    /// Discard even the old canvas still being posted during a window switch.
    discard_on_release: bool,
}

struct Shared {
    slots: Mutex<Slots>,
    work: Condvar,
    idle: Condvar,
}

impl Shared {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The present thread and the canvas buffers it shares with the UI.
#[derive(Default)]
pub struct Presenter {
    shared: Option<Arc<Shared>>,
    /// The UI canvas holds no buffer (it was handed over).
    lent: bool,
    /// The paint the UI canvas's buffer holds.
    holds: u64,
    /// The rows that alone changed in the frame about to be queued.
    rows: Option<std::ops::Range<usize>>,
    /// The second buffer exists (the first is the UI canvas's own).
    second: bool,
    /// Starting the present thread failed.
    no_thread: bool,
    /// A redraw waits for a buffer: further redraw requests are dropped
    /// until the present thread wakes the UI (`PresentDone`).
    parked: bool,
    /// The present worker must release the previous window first.
    switching: bool,
    /// Compares frames when presenting with damage is on.
    tracker: DamageTracker,
    /// The window has no posted frame: what uncovers it after the first.
    cover: Option<fn()>,
    /// Acknowledge a window transition only after a normal frame is visible.
    normal_post: Option<(i64, fn(i64))>,
    /// What the GPU draws of the page in the frame being painted (taken by `queue`).
    scene: Option<super::gpu::ui::SceneJob>,
    #[cfg(test)]
    present: Option<PresentFn>,
}

impl Presenter {
    fn shared(&mut self, redraw: fn()) -> Arc<Shared> {
        let no_thread = &mut self.no_thread;
        #[cfg(all(test, not(target_os = "android")))]
        let present: PresentFn = self.present.expect("test present function");
        self.shared.get_or_insert_with(|| {
            let shared = Arc::new(Shared { slots: Mutex::default(), work: Condvar::new(), idle: Condvar::new() });
            let worker = shared.clone();
            // Without the thread every frame is presented by the UI.
            *no_thread = std::thread::Builder::new()
                .name("rh-present".into())
                .spawn(move || {
                    #[cfg(target_os = "android")]
                    run(&worker, redraw, NativeSink::default());
                    #[cfg(all(test, not(target_os = "android")))]
                    run(&worker, redraw, present);
                })
                .is_err();
            shared
        }).clone()
    }

    /// Keep a single present thread for the single native window. A job
    /// already on the GPU may finish, but no waiting frame, scene, canvas
    /// or damage history is reusable by the other browser window.
    pub fn change_window(&mut self) {
        self.normal_post = None;
        self.lent = false;
        self.holds = 0;
        self.rows = None;
        self.second = false;
        self.parked = false;
        self.tracker.reset();
        self.cover = None;
        self.scene = None;
        let Some(shared) = self.shared.as_ref().filter(|_| !self.no_thread) else { return };
        self.switching = true;
        let mut slots = shared.slots();
        slots.waiting = false;
        slots.pending = None;
        slots.spare.clear();
        slots.reveal = None;
        slots.release_requested = true;
        slots.discard_on_release = true;
        shared.work.notify_one();
    }

    pub fn on_normal_post(&mut self, ticket: Option<i64>, ack: fn(i64)) {
        self.normal_post = ticket.map(|id| (id, ack));
    }

    /// A redraw is parked until the present thread returns a buffer.
    pub fn parked(&self) -> bool {
        self.parked
    }

    /// The present thread woke the UI: redraws may be requested again.
    pub fn unpark(&mut self) {
        self.parked = false;
    }

    /// The window has no frame yet (the app started, or its surface went
    /// away): `reveal` runs after one is posted.
    pub fn cover(&mut self, reveal: fn()) {
        self.cover = Some(reveal);
    }

    /// The UI thread posted a frame itself.
    pub fn posted_by_ui(&mut self) {
        if let Some(reveal) = self.cover.take() {
            reveal();
        }
    }

    /// False when the present thread could not be started.
    pub fn available(&self) -> bool {
        !self.no_thread
    }

    /// Give `canvas` a buffer to paint into. With `threaded` false the UI
    /// presents the next frame itself, which needs the present thread idle
    /// too. False when that has to wait: `redraw` then runs once the
    /// present thread returns a buffer (the UI never blocks on it).
    pub fn begin(&mut self, canvas: &mut Canvas, threaded: bool, redraw: fn()) -> bool {
        if !self.lent && !self.switching && (threaded || self.shared.is_none()) {
            return true;
        }
        let shared = self.shared(redraw);
        let mut slots = shared.slots();
        if slots.discard_on_release || (!threaded && (slots.busy || slots.pending.is_some())) {
            slots.waiting = true;
            self.parked = true;
            scrollstats::count(Stat::UiDeferred);
            return false;
        }
        self.switching = false;
        if !self.lent {
            return true;
        }
        let buffer = match slots.spare.pop() {
            Some(buffer) => buffer,
            None if !self.second => {
                self.second = true;
                Painted::default()
            }
            // Both buffers are queued or being presented.
            None => {
                slots.waiting = true;
                self.parked = true;
                scrollstats::count(Stat::UiDeferred);
                return false;
            }
        };
        drop(slots);
        take_buffer(canvas, buffer.0);
        self.holds = buffer.1;
        self.lent = false;
        true
    }

    /// Queue the painted canvas (`full`-sized window, canvas at `origin`,
    /// `bg` around it) for the present thread. The canvas gets a free
    /// buffer back, if any. False when the window has no native handle
    /// (nothing was queued).
    #[cfg(target_os = "android")]
    pub fn finish(&mut self, window: &winit::window::Window, canvas: &mut Canvas, full: (usize, usize), origin: (usize, usize), bg: u32, redraw: fn()) -> bool {
        let Some(handle) = native::native_window(window) else { return false };
        // SAFETY: the handle is the live window of this app; `WindowRef`
        // releases the reference after the present.
        unsafe { native::ANativeWindow_acquire(handle) };
        self.queue(Some(WindowRef(handle)), canvas, full, origin, bg, redraw)
    }

    fn queue(&mut self, window: Option<WindowRef>, canvas: &mut Canvas, full: (usize, usize), origin: (usize, usize), bg: u32, redraw: fn()) -> bool {
        let shared = self.shared(redraw);
        if self.no_thread {
            return false;
        }
        let size = (canvas.width as usize, canvas.height as usize);
        // The GPU presenter always works from damage (the upload is the cost it
        // saves); the CPU path keeps its opt-in.
        let gpu = super::gpu::enabled();
        let scene = self.scene.take();
        let rows = self.rows.take();
        let dirty = if present_damage::enabled() || gpu {
            let key = [full.0, full.1, origin.0, origin.1, bg as usize].iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &v| (h ^ v as u64).wrapping_mul(0x100_0000_01b3));
            super::gpu::ui::window_damage(&mut self.tracker, &canvas.data, size, key, scene.as_ref(), rows)
        } else {
            None
        };
        let reveal = self.cover.take();
        let mut job = Job {
            window, canvas: std::mem::take(&mut canvas.data), holds: self.holds, size, full, origin,
            bg, dirty, gpu, reveal, scene, normal_post: self.normal_post,
        };
        let mut slots = shared.slots();
        // A frame replaced before it was shown leaves its changes to this one.
        if let Some(old) = &slots.pending {
            job.dirty = if old.size == job.size { present_damage::union(job.dirty, old.dirty) } else { None };
            job.reveal = job.reveal.or(old.reveal);
        }
        let reuse = match slots.pending.replace(job) {
            Some(old) => {
                scrollstats::count(Stat::UiDropped);
                Some((old.canvas, old.holds))
            }
            None => slots.spare.pop(),
        };
        drop(slots);
        shared.work.notify_one();
        match reuse {
            Some((buffer, holds)) => {
                take_buffer(canvas, buffer);
                self.holds = holds;
            }
            None => self.lent = true,
        }
        true
    }

    /// Which paint the canvas holds: what [`Self::set_holds`] said of its
    /// buffer (0: unknown). The buffers take turns, so it can be an older one.
    pub fn holds(&self) -> u64 {
        self.holds
    }

    /// The canvas now holds `paint`, whole. `rows`: it differs from the frame
    /// queued last in these rows only.
    pub fn set_holds(&mut self, paint: u64, rows: Option<std::ops::Range<usize>>) {
        self.holds = paint;
        self.rows = rows;
    }

    /// The page of the frame about to be queued is drawn by the GPU from
    /// `scene` (set after painting, before `finish`).
    pub fn set_scene(&mut self, scene: Option<super::gpu::ui::SceneJob>) {
        self.scene = scene;
    }

    /// Whether a frame failed since the last call.
    pub fn take_failed(&mut self) -> bool {
        let Some(shared) = &self.shared else { return false };
        let mut slots = shared.slots();
        // A frame that was to uncover the window was not posted.
        self.cover = self.cover.or(slots.reveal.take());
        std::mem::take(&mut slots.failed)
    }

    /// Wait up to `limit` until no frame is pending or being presented,
    /// and give the UI canvas a buffer back if it holds none (before the
    /// native window goes away). With `release`, spare buffers are freed.
    pub fn drain(&mut self, canvas: &mut Canvas, release: bool, limit: std::time::Duration) {
        // The window may be replaced after this: its next frame is whole.
        self.tracker.reset();
        let Some(shared) = self.shared.clone() else { return };
        let deadline = std::time::Instant::now() + limit;
        let spare = {
            let mut slots = shared.slots();
            while slots.busy || slots.pending.is_some() {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                slots = shared.idle.wait_timeout(slots, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            // The native window goes away after this: the GPU surface made
            // for it is destroyed first, by the present thread.
            if release {
                slots.release_requested = true;
                shared.work.notify_one();
                while slots.release_requested {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    slots = shared.idle.wait_timeout(slots, left).unwrap_or_else(|e| e.into_inner()).0;
                }
            }
            slots.waiting = false;
            std::mem::take(&mut slots.spare)
        };
        self.parked = false;
        let mut spare = spare.into_iter();
        if self.lent {
            // A buffer still in flight comes back as a spare later.
            let (buffer, holds) = spare.next().unwrap_or_default();
            take_buffer(canvas, buffer);
            self.holds = holds;
            self.lent = false;
        }
        if release {
            self.second = false;
        } else {
            shared.slots().spare.extend(spare);
        }
    }
}

/// Install `buffer` as the canvas pixels, sized for the canvas (its old
/// contents are painted over by the next frame).
fn take_buffer(canvas: &mut Canvas, buffer: Vec<u32>) {
    #[cfg(test)]
    let lazy = super::gpu::enabled() || tests::LAZY.with(|l| l.get());
    #[cfg(not(test))]
    let lazy = super::gpu::enabled();
    take_buffer_with(canvas, buffer, lazy);
}

/// With `lazy` (the GPU draws the page from tiles, so the page area of the
/// canvas is never painted) a new buffer starts as untouched zero pages and
/// only the rows the UI paints become resident.
fn take_buffer_with(canvas: &mut Canvas, mut buffer: Vec<u32>, lazy: bool) {
    let len = canvas.width as usize * canvas.height as usize;
    if buffer.is_empty() && lazy {
        canvas.data = lazy_zeroed(len);
        return;
    }
    buffer.resize(len, 0xffffff);
    canvas.data = buffer;
}

/// Size the UI canvas for a `w` x `h` window. With `lazy` the pixels start
/// as untouched zero pages (see [`take_buffer_with`]); otherwise white.
pub(crate) fn resize_canvas(canvas: &mut Canvas, w: u32, h: u32, lazy: bool) {
    if !lazy {
        canvas.resize(w, h);
        return;
    }
    canvas.resize(0, 0);
    canvas.data = Vec::new();
    canvas.width = w;
    canvas.height = h;
    canvas.data = lazy_zeroed(w as usize * h as usize);
}

/// `len` zero pixels whose pages are not resident until written: a canvas
/// buffer of a phone-sized window is 10 MB, and the GPU path paints only
/// the chrome rows and the patches of it.
pub(crate) fn lazy_zeroed(len: usize) -> Vec<u32> {
    let mut v = vec![0u32; len];
    #[cfg(unix)]
    {
        // An allocator may hand out recycled (already resident) memory for a
        // zeroed block; give any whole pages back (they read as zeros).
        const PAGE: usize = 4096;
        let start = v.as_mut_ptr() as usize;
        let end = start + len * 4;
        let (a, b) = ((start + PAGE - 1) & !(PAGE - 1), end & !(PAGE - 1));
        if len * 4 >= 1 << 20 && b > a {
            // SAFETY: the range lies inside the allocation `v` owns (private
            // anonymous memory); DONTNEED discards it and it reads as zeros.
            unsafe { libc::madvise(a as *mut c_void, b - a, libc::MADV_DONTNEED) };
        }
    }
    v
}

/// Bytes of `pixels` whose pages are resident (Linux; for tests).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn resident_bytes(pixels: &[u32]) -> usize {
    let page = 4096usize;
    let start = pixels.as_ptr() as usize & !(page - 1);
    let end = pixels.as_ptr() as usize + pixels.len() * 4;
    let n = (end - start).div_ceil(page);
    let mut vec = vec![0u8; n];
    // SAFETY: `vec` has one byte per page of the range.
    let r = unsafe { libc::mincore(start as *mut c_void, n * page, vec.as_mut_ptr()) };
    assert_eq!(r, 0);
    vec.iter().filter(|b| **b & 1 != 0).count() * page
}

fn run(shared: &Shared, redraw: fn(), mut sink: impl Sink) {
    // Whether the frame before was posted: a window that missed one is
    // written whole.
    let mut last_posted = true;
    loop {
        let mut job = {
            let mut slots = shared.slots();
            loop {
                if slots.release_requested {
                    // A change of profile also retires any last in-flight
                    // buffer. Wake a redraw that waited for this release.
                    sink.release();
                    slots.release_requested = false;
                    last_posted = false;
                    if std::mem::take(&mut slots.discard_on_release) {
                        slots.spare.clear();
                        slots.reveal = None;
                        slots.failed = false;
                        let wake = std::mem::take(&mut slots.waiting);
                        shared.idle.notify_all();
                        drop(slots);
                        if wake { redraw(); }
                        slots = shared.slots();
                        continue;
                    }
                    shared.idle.notify_all();
                }
                if let Some(job) = slots.pending.take() {
                    slots.busy = true;
                    break job;
                }
                slots = shared.work.wait(slots).unwrap_or_else(|e| e.into_inner());
            }
        };
        if !last_posted {
            job.dirty = None;
        }
        let posted = sink.present(&job);
        last_posted = posted;
        if posted {
            if let Some((ticket, ack)) = job.normal_post { ack(ticket); }
        }
        let Job { window, canvas, holds, reveal, .. } = job;
        drop(window);
        let reveal = match reveal {
            Some(reveal) if posted => {
                reveal();
                None
            }
            reveal => reveal,
        };
        let wake = {
            let mut slots = shared.slots();
            slots.busy = false;
            slots.spare.push((canvas, holds));
            slots.failed |= !posted;
            slots.reveal = slots.reveal.or(reveal);
            let wake = std::mem::take(&mut slots.waiting) || !posted;
            shared.idle.notify_all();
            wake
        };
        if wake {
            redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    rabbithole_tls::thread_local! {
        /// Make new buffers lazy on this thread, as with the GPU on.
        pub(super) static LAZY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[test]
    fn swizzle_orders_bytes_as_rgbx() {
        // 0x00RRGGBB in, bytes R G B 0xff in memory out.
        assert_eq!(swizzle(0x0011_2233).to_le_bytes(), [0x11, 0x22, 0x33, 0xff]);
    }

    /// Present jobs only while the gate is open; record the first pixel.
    static GATE: Mutex<bool> = Mutex::new(false);
    static GATE_CV: Condvar = Condvar::new();
    static SHOWN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static REDRAWS: AtomicUsize = AtomicUsize::new(0);

    fn gated(job: &Job) -> bool {
        let mut open = GATE.lock().unwrap();
        while !*open {
            open = GATE_CV.wait(open).unwrap();
        }
        SHOWN.lock().unwrap().push(job.canvas[0]);
        job.canvas[1] == 0
    }

    fn set_gate(open: bool) {
        *GATE.lock().unwrap() = open;
        GATE_CV.notify_all();
    }

    fn redraw() {
        REDRAWS.fetch_add(1, SeqCst);
    }

    fn paint(canvas: &mut Canvas, value: u32) {
        assert_eq!(canvas.data.len(), (canvas.width * canvas.height) as usize);
        canvas.data.fill(0);
        canvas.data[0] = value;
    }

    #[test]
    fn two_buffers_circulate_and_only_the_newest_waiting_frame_is_shown() {
        set_gate(false);
        let mut p = Presenter { present: Some(gated), ..Default::default() };
        let mut canvas = Canvas::new(4, 2);
        let first = canvas.data.as_ptr();
        assert!(p.begin(&mut canvas, true, redraw));
        paint(&mut canvas, 1);
        assert!(p.queue(None, &mut canvas, (4, 2), (0, 0), 0, redraw));
        // The first frame holds the only buffer: a second one is made.
        assert!(p.begin(&mut canvas, true, redraw));
        assert_ne!(canvas.data.as_ptr(), first);
        paint(&mut canvas, 2);
        assert!(p.queue(None, &mut canvas, (4, 2), (0, 0), 0, redraw));
        // No third buffer: the UI waits unless frame 2 replaced frame 1.
        let replaced = !canvas.data.is_empty();
        assert_eq!(p.begin(&mut canvas, true, redraw), replaced);
        // Presenting on the UI thread waits until the present thread is idle.
        assert!(!p.begin(&mut canvas, false, redraw));
        set_gate(true);
        while !p.begin(&mut canvas, true, redraw) {
            std::thread::yield_now();
        }
        paint(&mut canvas, 3);
        let t = std::time::Instant::now();
        while !p.begin(&mut canvas, false, redraw) {
            assert!(t.elapsed().as_secs() < 10);
            std::thread::yield_now();
        }
        assert_eq!(canvas.data[0], 3, "the UI keeps its canvas");
        p.drain(&mut canvas, false, std::time::Duration::from_secs(10));
        let shown = SHOWN.lock().unwrap().clone();
        assert!(shown == [1, 2] || shown == [2], "{shown:?}");
        assert_eq!(canvas.data[0], 3, "the UI keeps its canvas");
        assert!(!p.take_failed());
    }

    #[test]
    fn frames_queued_faster_than_the_present_thread_runs_are_coalesced() {
        /// Whether presents may finish, and the first pixel of every job taken.
        static BLOCK: Mutex<(bool, Vec<u32>)> = Mutex::new((false, Vec::new()));
        static BLOCK_CV: Condvar = Condvar::new();
        fn blocked(job: &Job) -> bool {
            let mut block = BLOCK.lock().unwrap();
            block.1.push(job.canvas[0]);
            BLOCK_CV.notify_all();
            while !block.0 {
                block = BLOCK_CV.wait(block).unwrap();
            }
            job.canvas[1] == 0
        }
        let mut p = Presenter { present: Some(blocked), ..Default::default() };
        let mut canvas = Canvas::new(4, 2);
        let queue = |p: &mut Presenter, canvas: &mut Canvas, value: u32| {
            assert!(p.begin(canvas, true, redraw), "no buffer for frame {value}");
            paint(canvas, value);
            assert!(p.queue(None, canvas, (4, 2), (0, 0), 0, redraw));
        };
        queue(&mut p, &mut canvas, 1);
        // The present thread has taken frame 1 and stays on it.
        let mut block = BLOCK.lock().unwrap();
        while block.1.is_empty() {
            block = BLOCK_CV.wait(block).unwrap();
        }
        drop(block);
        queue(&mut p, &mut canvas, 2);
        // Both buffers are out: the UI is turned away at once, however often it asks.
        for _ in 0..100 {
            assert!(!p.begin(&mut canvas, true, redraw));
            assert!(p.parked());
        }
        // With a buffer to paint into (a third one, for this test), each new
        // frame takes the place of the waiting one and hands its buffer back.
        p.shared(redraw).slots().spare.push(Default::default());
        for value in 3..=100 {
            queue(&mut p, &mut canvas, value);
        }
        BLOCK.lock().unwrap().0 = true;
        BLOCK_CV.notify_all();
        p.drain(&mut canvas, false, std::time::Duration::from_secs(60));
        assert_eq!(BLOCK.lock().unwrap().1, [1, 100], "only the newest of the waiting frames is presented");
    }

    #[test]
    fn a_failed_frame_wakes_the_ui_and_drain_returns_its_buffer() {
        set_gate(true);
        fn fail(job: &Job) -> bool {
            job.canvas.is_empty()
        }
        let mut p = Presenter { present: Some(fail), ..Default::default() };
        let mut canvas = Canvas::new(3, 3);
        let before = REDRAWS.load(SeqCst);
        assert!(p.queue(None, &mut canvas, (3, 3), (0, 0), 0, redraw));
        // Two buffers were never made: the UI holds none now.
        assert!(canvas.data.is_empty());
        p.drain(&mut canvas, true, std::time::Duration::from_secs(10));
        assert_eq!(canvas.data.len(), 9);
        let t = std::time::Instant::now();
        while REDRAWS.load(SeqCst) == before {
            assert!(t.elapsed().as_secs() < 10, "the failure wakes the UI");
            std::thread::yield_now();
        }
        assert!(p.take_failed());
        assert!(!p.take_failed());
        // Nothing is in flight: the UI paints right away.
        assert!(p.begin(&mut canvas, true, redraw));
    }

    /// A GPU scene whose only window quads are `regions`.
    #[cfg(target_os = "linux")]
    fn window_scene(w: usize, h: usize, regions: &[super::present_damage::DRect]) -> super::super::gpu::ui::SceneJob {
        use super::super::gpu::scene::{cpu_plan, Blend, CpuReason, IRect, Quad, Source};
        let full = IRect { x: 0, y: 0, w: w as i32, h: h as i32 };
        let mut plan = cpu_plan((w as u32, h as u32), full, CpuReason::NoFrame);
        plan.cpu = None;
        plan.quads = regions.iter().map(|r| Quad {
            source: Source::Window,
            dest: IRect { x: r.x as i32, y: r.y as i32, w: r.w as i32, h: r.h as i32 },
            src: (r.x as i32, r.y as i32),
            blend: Blend::Opaque,
            opacity: 1.0,
            xf: None,
        }).collect();
        super::super::gpu::ui::SceneJob { plan, epoch: 0, patches: Vec::new() }
    }

    /// The UI process holds two canvas buffers and a damage tracker for the
    /// window. With the GPU drawing the page, only the rows the UI paints
    /// (chrome bars, patches) may be resident, not three windows of pixels.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_gpu_window_keeps_only_the_painted_rows_resident() {
        use super::present_damage::DRect;
        set_gate(true);
        LAZY.with(|l| l.set(true));
        fn done(_: &Job) -> bool { true }
        let (w, h) = (1080usize, 2340usize);
        let window = w * h * 4;
        let mut p = Presenter { present: Some(done), ..Default::default() };
        let mut canvas = Canvas::new(1, 1);
        resize_canvas(&mut canvas, w as u32, h as u32, true);
        // The chrome bars and one patch: what the UI paints in GPU mode.
        let regions = [DRect { x: 0, y: 0, w, h: 220 }, DRect { x: 0, y: h - 160, w, h: 160 }, DRect { x: 0, y: 1000, w, h: 300 }];
        let paint_regions = |c: &mut Canvas, v: u32| {
            for r in &regions { for y in r.y..r.bottom() { c.data[y * w + r.x..y * w + r.right()].fill(v); } }
        };
        let painted: usize = regions.iter().map(|r| r.w * r.h * 4).sum();
        let mut resident = 0usize;
        for i in 0..6u32 {
            while !p.begin(&mut canvas, true, redraw) {
                std::thread::yield_now();
            }
            paint_regions(&mut canvas, i + 1);
            resident = resident_bytes(&canvas.data);
            assert!(resident <= painted + 8 * 4096, "ui canvas {resident} of {window}");
            // As the GPU frame does: a scene whose window quads are the painted
            // regions, so `queue` compares only those (without a scene it
            // would diff, and so read, the whole canvas).
            p.set_scene(Some(window_scene(w, h, &regions)));
            assert!(p.queue(None, &mut canvas, (w, h), (0, 0), 0, redraw));
        }
        p.drain(&mut canvas, false, std::time::Duration::from_secs(10));
        let spare: usize = p.shared.as_ref().unwrap().slots().spare.iter().map(|b| resident_bytes(&b.0)).sum();
        let total = resident + spare + p.tracker.retained_bytes();
        // Three window-sized buffers used to be resident (30 MB); now only the
        // painted rows of each (about 3 x 29 % of one window here).
        assert!(total <= 3 * painted + 24 * 4096, "{total} bytes resident, window is {window}");
        assert!(total < window, "{total} of {window}");
    }

    #[test]
    fn changing_windows_retires_pending_pixels_even_if_the_painter_is_busy() {
        let shared = Arc::new(Shared { slots: Mutex::default(), work: Condvar::new(), idle: Condvar::new() });
        let mut p = Presenter { shared: Some(shared.clone()), present: Some(|_| true), ..Default::default() };
        let mut canvas = Canvas::new(4, 2);
        paint(&mut canvas, 123);
        p.set_holds(9, Some(1..2));
        assert!(p.queue(None, &mut canvas, (4, 2), (0, 0), 0, redraw));
        shared.slots().busy = true;
        p.change_window();
        assert_eq!(p.holds(), 0);
        assert!(shared.slots().pending.is_none());
        assert!(!p.begin(&mut canvas, false, redraw));
        assert!(shared.slots().waiting);
    }

    #[test]
    fn the_window_is_uncovered_only_after_a_frame_is_posted() {
        static REVEALS: AtomicUsize = AtomicUsize::new(0);
        fn reveal() {
            REVEALS.fetch_add(1, SeqCst);
        }
        // The canvas' first pixel says whether the sink posts the frame.
        fn sink(job: &Job) -> bool {
            job.canvas[0] != 0
        }
        let mut p = Presenter { present: Some(sink), ..Default::default() };
        let mut canvas = Canvas::new(4, 2);
        let show = |p: &mut Presenter, canvas: &mut Canvas, posts: u32| {
            while !p.begin(canvas, true, redraw) {
                std::thread::yield_now();
            }
            paint(canvas, posts);
            assert!(p.queue(None, canvas, (4, 2), (0, 0), 0, redraw));
            p.drain(canvas, false, std::time::Duration::from_secs(10));
        };
        static NORMAL: AtomicUsize = AtomicUsize::new(0);
        p.on_normal_post(Some(7), |n| NORMAL.store(n as usize, SeqCst));
        p.cover(reveal);
        assert_eq!(REVEALS.load(SeqCst), 0);
        show(&mut p, &mut canvas, 0);
        assert_eq!(REVEALS.load(SeqCst), 0, "nothing was posted");
        assert_eq!(NORMAL.load(SeqCst), 0);
        assert!(p.take_failed());
        show(&mut p, &mut canvas, 1);
        assert_eq!(REVEALS.load(SeqCst), 1);
        assert_eq!(NORMAL.load(SeqCst), 7);
        p.on_normal_post(None, |_| unreachable!());
        show(&mut p, &mut canvas, 1);
        assert_eq!(REVEALS.load(SeqCst), 1, "once per cover");
        // The surface went away: the next one is covered again.
        p.cover(reveal);
        p.posted_by_ui();
        assert_eq!(REVEALS.load(SeqCst), 2);
    }
}
