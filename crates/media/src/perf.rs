//! Process-wide counters for the path of a video picture from the player to
//! the window: hand-off into the page, page repaint, window composition and
//! presentation. Each counter is one relaxed atomic add, so they stay on in
//! release builds. `summary` turns the change since its previous call into
//! one line (logged by the app every ten seconds while video is playing) and
//! `about_text` is what `about:media` shows.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub enum Counter {
    /// Pictures the page took from the players (`mediaFrame` hits).
    Handoffs,
    /// Of which copied into the page's image (the rest was composited by the
    /// window directly).
    HandoffCopies,
    /// Time spent copying a picture into the page's image, ns.
    HandoffNs,
    /// Bytes of RGBA copied for those hand-offs.
    HandoffBytes,
    /// Page repaints triggered by a new picture.
    Paints,
    /// Time spent in those repaints (layout flush, raster, frame delivery), ns.
    PaintNs,
    /// Times a player asked the window to redraw.
    Wakes,
    /// Wake-ups that were not already pending.
    WakesSent,
    /// Window redraws.
    Redraws,
    /// Time composing the window (page blit, video scaling, chrome), ns.
    ComposeNs,
    /// Of which scaling the video layer, ns.
    VideoLayerNs,
    /// Video layer composites.
    VideoLayers,
    /// Time copying the composed window into the surface buffer, ns.
    CopyNs,
    /// Time in the surface present call, ns.
    PresentNs,
    /// Pictures a player put on its output because they were due.
    Shown,
    /// Pictures a player skipped because a newer one was already due.
    LateDrops,
    /// Pictures the decoders returned (every platform decoder, per picture).
    Decoded,
    /// Decoded pictures thrown away because they precede a seek target.
    SkippedBeforeSeek,
    /// Decoded pictures thrown away from the queue by a seek or restart.
    Flushed,
    /// Pictures replaced on a player's output before anything read them.
    Overwritten,
    /// Gaps between consecutive shown pictures of a player (count).
    PtsGaps,
    /// Sum of those gaps in the media timeline, microseconds.
    PtsGapUs,
    /// Output buffers a platform decoder produced but could not convert.
    Unconverted,
    /// Window redraws requested by a new picture (`VideoReady`).
    RedrawsVideo,
    /// Window redraws requested by a new page frame.
    RedrawsFrame,
    /// Window redraws requested by the event loop's timed wake-ups.
    RedrawsTimer,
}

const COUNTERS: usize = 26;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
static VALUES: [AtomicU64; COUNTERS] = [ZERO; COUNTERS];

pub fn add(counter: Counter, n: u64) {
    VALUES[counter as usize].fetch_add(n, Relaxed);
}

/// The running total of a counter (for tests and diagnostics).
pub fn total(counter: Counter) -> u64 {
    VALUES[counter as usize].load(Relaxed)
}

/// Adds the time since its creation to a counter when dropped.
pub struct Timer(Counter, Instant);

pub fn timer(counter: Counter) -> Timer {
    Timer(counter, Instant::now())
}

impl Drop for Timer {
    fn drop(&mut self) {
        add(self.0, self.1.elapsed().as_nanos() as u64);
    }
}

fn read() -> [u64; COUNTERS] {
    let mut out = [0; COUNTERS];
    for (o, v) in out.iter_mut().zip(&VALUES) {
        *o = v.load(Relaxed);
    }
    out
}

struct Last {
    at: Instant,
    values: [u64; COUNTERS],
    line: String,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// What each live decoder reported: (id, text), set by the platform decoders.
static DECODERS: Mutex<Vec<(usize, Instant, String)>> = Mutex::new(Vec::new());

/// Describe the decoder `id` (name, output layout) for `about:media`.
pub fn set_decoder_note(id: usize, text: String) {
    let mut notes = DECODERS.lock().unwrap_or_else(|e| e.into_inner());
    match notes.iter_mut().find(|n| n.0 == id) {
        Some(n) => n.2 = text,
        None => notes.push((id, Instant::now(), text)),
    }
}

/// The decoder `id` was closed.
pub fn clear_decoder_note(id: usize) {
    DECODERS.lock().unwrap_or_else(|e| e.into_inner()).retain(|n| n.0 != id);
}

fn decoder_notes() -> Vec<String> {
    DECODERS.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|n| format!("{}; open {} s", n.2, n.1.elapsed().as_secs())).collect()
}

/// Why videos could not be composited as layers in the current window,
/// with how many times each reason was noted.
static LAYER_REJECTS: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());

/// Remember why a video could not be composited as a layer (counted per
/// reason; the summary line shows the reasons of its window and starts over).
pub fn note_layer_reject(reason: &'static str) {
    let mut r = LAYER_REJECTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = r.iter_mut().find(|e| e.0 == reason) {
        e.1 = e.1.saturating_add(1);
    } else if r.len() < 16 {
        r.push((reason, 1));
    }
}

/// "a x3, b x1": the most frequent reason first.
fn format_rejects(mut rejects: Vec<(&'static str, u32)>) -> String {
    rejects.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    rejects.iter().map(|(r, n)| format!("{r} x{n}")).collect::<Vec<_>>().join(", ")
}

/// The reasons noted since the last call (and forget them).
fn take_rejects() -> String {
    format_rejects(std::mem::take(&mut *LAYER_REJECTS.lock().unwrap_or_else(|e| e.into_inner())))
}

/// A one-line summary of the last `period` or more, when pictures reached the
/// page or the window since the previous summary; `None` before `period` has
/// passed or when nothing moved.
pub fn summary(period: Duration) -> Option<String> {
    let now = Instant::now();
    let values = read();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none() {
        *last = Some(Last { at: now, values, line: String::new() });
        return None;
    }
    let prev = last.as_mut()?;
    let secs = now.duration_since(prev.at).as_secs_f64();
    if secs < period.as_secs_f64() {
        return None;
    }
    let d = |c: Counter| values[c as usize].saturating_sub(prev.values[c as usize]);
    let moved = d(Counter::Handoffs) > 0 || d(Counter::VideoLayers) > 0 || d(Counter::Shown) > 0 || d(Counter::Decoded) > 0;
    let mut line = format_line(secs, &d);
    let rejects = take_rejects();
    if !rejects.is_empty() {
        line.push_str(" | layer-reject: ");
        line.push_str(&rejects);
    }
    prev.at = now;
    prev.values = values;
    if moved {
        prev.line = line.clone();
        Some(line)
    } else {
        None
    }
}

/// The picture rate of the content: shown pictures per second of media time
/// between them ("?" before two pictures were shown).
fn content_fps(gaps: u64, gap_us: u64) -> String {
    if gaps == 0 || gap_us == 0 {
        return "?".to_string();
    }
    format!("{:.1}", gaps as f64 * 1e6 / gap_us as f64)
}

fn format_line(secs: f64, d: &dyn Fn(Counter) -> u64) -> String {
    let per = |c: Counter| d(c) as f64 / secs;
    let avg_ms = |ns: Counter, n: Counter| d(ns) as f64 / d(n).max(1) as f64 / 1e6;
    format!(
        "decoded {:.1}/s, content {} fps | players shown {:.1}/s late-dropped {:.1}/s (seek-skipped {:.1}/s, flushed {:.1}/s, overwritten unread {:.1}/s, unconvertible {:.1}/s) | page handoffs {:.1}/s (copied {:.1}/s, {:.2} ms each, {:.1} MB/s) paints {:.1}/s ({:.2} ms) | wakes {:.1}/s sent {:.1}/s | window redraws {:.1}/s (from pictures {:.1}/s, page frames {:.1}/s, timer {:.1}/s, other {:.1}/s) compose {:.2} ms (video layer {:.2} ms x{:.1}/s) copy {:.2} ms present {:.2} ms",
        per(Counter::Decoded),
        content_fps(d(Counter::PtsGaps), d(Counter::PtsGapUs)),
        per(Counter::Shown),
        per(Counter::LateDrops),
        per(Counter::SkippedBeforeSeek),
        per(Counter::Flushed),
        per(Counter::Overwritten),
        per(Counter::Unconverted),
        per(Counter::Handoffs),
        per(Counter::HandoffCopies),
        avg_ms(Counter::HandoffNs, Counter::HandoffCopies),
        d(Counter::HandoffBytes) as f64 / secs / 1048576.0,
        per(Counter::Paints),
        avg_ms(Counter::PaintNs, Counter::Paints),
        per(Counter::Wakes),
        per(Counter::WakesSent),
        per(Counter::Redraws),
        per(Counter::RedrawsVideo),
        per(Counter::RedrawsFrame),
        per(Counter::RedrawsTimer),
        (d(Counter::Redraws) as f64 - (d(Counter::RedrawsVideo) + d(Counter::RedrawsFrame) + d(Counter::RedrawsTimer)) as f64).max(0.0) / secs,
        avg_ms(Counter::ComposeNs, Counter::Redraws),
        avg_ms(Counter::VideoLayerNs, Counter::VideoLayers),
        per(Counter::VideoLayers),
        avg_ms(Counter::CopyNs, Counter::Redraws),
        avg_ms(Counter::PresentNs, Counter::Redraws),
    )
}

/// Text for `about:media`: the last summary and the live decoders.
pub fn about_text() -> String {
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|l| l.line.clone()).unwrap_or_default();
    let mut out = String::new();
    out.push_str("Last ten-second summary:\n");
    out.push_str(if last.is_empty() { "(no video has played yet)" } else { &last });
    out.push_str("\n\nDecoders:\n");
    let notes = decoder_notes();
    if notes.is_empty() {
        out.push_str("(none open)\n");
    }
    for n in notes {
        out.push_str(&n);
        out.push('\n');
    }
    out
}

/// Whether the video fast paths are on. They are unless `RH_MEDIA_FAST=0`
/// (desktop) or the system property `debug.rabbithole.mediafast` is `0`
/// (Android); the switch exists to compare against the previous behaviour.
pub fn fast_path() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(target_os = "android")]
        {
            extern "C" {
                fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
            }
            let mut buf = [0 as std::ffi::c_char; 92];
            // SAFETY: valid NUL-terminated name; `buf` is PROP_VALUE_MAX bytes and gets NUL-terminated.
            let n = unsafe { __system_property_get(c"debug.rabbithole.mediafast".as_ptr(), buf.as_mut_ptr()) };
            !(n == 1 && buf[0] as u8 == b'0')
        }
        #[cfg(not(target_os = "android"))]
        {
            std::env::var("RH_MEDIA_FAST").as_deref() != Ok("0")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_reports_rates_and_averages() {
        let d = |c: Counter| match c {
            Counter::Handoffs | Counter::HandoffCopies => 60,
            Counter::HandoffNs => 60 * 2_000_000,
            Counter::Redraws => 20,
            Counter::ComposeNs => 20 * 10_000_000,
            _ => 0,
        };
        let line = format_line(2.0, &d);
        assert!(line.contains("handoffs 30.0/s (copied 30.0/s, 2.00 ms each"), "{line}");
        assert!(line.contains("window redraws 10.0/s (from pictures 0.0/s, page frames 0.0/s, timer 0.0/s, other 10.0/s) compose 10.00 ms"), "{line}");
    }

    #[test]
    fn content_rate_and_discards_are_reported() {
        assert_eq!(content_fps(0, 0), "?");
        // 15 gaps of 1/15 s: a 15 fps picture sequence.
        assert_eq!(content_fps(15, 1_000_000), "15.0");
        let d = |c: Counter| match c {
            Counter::Decoded => 300,
            Counter::Shown => 160,
            Counter::SkippedBeforeSeek => 90,
            Counter::Flushed => 30,
            Counter::Overwritten => 20,
            _ => 0,
        };
        let line = format_line(10.0, &d);
        assert!(line.starts_with("decoded 30.0/s, content ? fps | players shown 16.0/s late-dropped 0.0/s (seek-skipped 9.0/s, flushed 3.0/s, overwritten unread 2.0/s, unconvertible 0.0/s)"), "{line}");
    }

    #[test]
    fn rejects_are_counted_per_window() {
        // (The reasons are process-wide: other tests may note their own.)
        let _ = take_rejects();
        for _ in 0..3 { note_layer_reject("test-reason-a"); }
        note_layer_reject("test-reason-b");
        for _ in 0..5 { note_layer_reject("test-reason-c"); }
        let window = take_rejects();
        let at = |r: &str| window.find(r).unwrap_or(usize::MAX);
        assert!(window.contains("test-reason-c x5, ") && window.contains("test-reason-a x3") && window.contains("test-reason-b x1"), "{window}");
        assert!(at("test-reason-c") < at("test-reason-a") && at("test-reason-a") < at("test-reason-b"), "most frequent first: {window}");
        // The next window starts empty.
        assert!(!take_rejects().contains("test-reason"));
        note_layer_reject("test-reason-b");
        assert!(take_rejects().contains("test-reason-b x1"));
    }

    #[test]
    fn rejects_formatting() {
        assert_eq!(format_rejects(vec![("frame-scaled", 58), ("focus-ring-over-video", 60)]), "focus-ring-over-video x60, frame-scaled x58");
        assert_eq!(format_rejects(Vec::new()), "");
    }

    #[test]
    fn decoder_notes_replace_and_clear() {
        set_decoder_note(0xfeed, "a".into());
        set_decoder_note(0xfeed, "b".into());
        assert_eq!(decoder_notes().iter().filter(|n| *n == "b; open 0 s").count(), 1);
        assert!(!decoder_notes().iter().any(|n| n.starts_with("a;")));
        clear_decoder_note(0xfeed);
        assert!(!decoder_notes().iter().any(|n| n.starts_with("b;")));
    }
}
